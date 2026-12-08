use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flasher_worker::backend::{clean_source, is_url};
use flasher_worker::bloat::{
    BloatManifest, BloatScanStatus, inspect_downloads_detailed, load_manifest, selected_paths,
};
use flasher_worker::bloat_storage::{DeletionPlan, delete_bloat, plan_deletion};
use flasher_worker::error::{CancelToken, disk_free_bytes};
use flasher_worker::http::{redact_output, terminate_child_tree};
use flasher_worker::layout::Catalog;
use flasher_worker::ota_catalog::{
    CatalogData, CatalogEntry, load_catalog, matching_odm, needs_matched_odm, releases_for,
    resolve_link, targets, uses_na_api,
};
use flasher_worker::updates::{UpdateInfo, check_for_updates};
use iced::Task;
use iced::widget::operation;
use iced::widget::scrollable::RelativeOffset;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::docs::{DocKind, DocState, DocTopic};

pub const APP_VERSION: &str = "1.0.15";
pub const DOCUMENTATION_URL: &str = "https://github.com/syedinsaf/Flasher_Builder#readme";
const SETTINGS_NAME: &str = ".flasher-builder.json";
const MAX_LOG_CHARS: usize = 200_000;

pub const STEP_LABELS: [&str; 5] = [
    "01  Prepare OTA",
    "02  Stage files",
    "03  Build images",
    "04  Package ZIP",
    "05  Complete",
];

pub const REGION_ORDER: [&str; 5] = ["GLO", "EU", "IN", "NA", "CN"];

static STEP_PROGRESS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"STEP\s+(\d+)\s*/\s*5").expect("step regex"));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Setup,
    History,
    Environment,
    Output,
    Docs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogChoice {
    pub index: usize,
    pub id: String,
    pub label: String,
}

impl std::fmt::Display for CatalogChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub title: String,
    pub region: String,
    pub version: String,
    pub created: String,
    pub folder: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskKind {
    Build,
    DownloadBloat,
    DownloadOta(bool),
    CheckSetup,
    SelfTest,
}

pub enum TaskEvent {
    Line(String),
    Finished(i32),
}

pub struct ActiveTask {
    pub kind: TaskKind,
    pub child: Arc<Mutex<Option<Child>>>,
    pub cancel_file: PathBuf,
    pub cancel_requested: bool,
    pub started_at: Instant,
    pub rx: mpsc::Receiver<TaskEvent>,
    pub result_payload: Option<Value>,
    pub ota_result_payload: Option<Value>,
    pub bloat_result_payload: Option<Value>,
    pub error_lines: Vec<String>,
}

pub struct BloatScanResult {
    pub generation: u64,
    pub status: Result<BloatScanStatus, String>,
}

pub struct CatalogFetchResult {
    pub generation: u64,
    pub data: Result<CatalogData, String>,
}

#[derive(Clone, Debug)]
pub enum ModalState {
    Alert {
        title: String,
        body: String,
    },
    ConfirmDeleteBloat {
        title: String,
        body: String,
        plan: Arc<DeletionPlan>,
    },
    ConfirmCancelTask,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
struct SavedSettings {
    #[serde(default)]
    device: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    source_mode: String,
    #[serde(default)]
    ota: String,
    #[serde(default)]
    base: String,
    #[serde(default)]
    ota_catalog_id: String,
    #[serde(default)]
    base_catalog_id: String,
    #[serde(default)]
    output: String,
    #[serde(default)]
    bloat_dir: String,
    #[serde(default)]
    zip_output: Option<bool>,
}

impl SavedSettings {
    fn path(root: &Path) -> PathBuf {
        root.join(SETTINGS_NAME)
    }

    fn load(root: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(Self::path(root)) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save(&self, root: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(Self::path(root), json);
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    Navigate(Page),
    SelectDevice(String),
    SelectKind(String),
    SelectRegion(String),
    SelectSourceMode(usize),
    OtaTextChanged(String),
    BaseTextChanged(String),
    BrowseOta,
    BrowseBase,
    PickedOtaFile(Option<PathBuf>),
    PickedBaseFile(Option<PathBuf>),
    FetchCatalog,
    SelectOtaChoice(CatalogChoice),
    SelectBaseChoice(CatalogChoice),
    DownloadOta(bool),
    PickedSaveOta { is_base: bool, entry_id: String, path: Option<PathBuf> },
    CopyOtaLink(bool),
    OpenBloatFolder,
    RecheckBloat,
    ChooseBloatFolder,
    PickedBloatFolder(Option<PathBuf>),
    DownloadBloat,
    DeleteBloat,
    SelectAbl(i32),
    OutputDirChanged(String),
    BrowseOutput,
    PickedOutputDir(Option<PathBuf>),
    ToggleZip(bool),
    BuildPackage,
    CancelTask,
    OpenOutputFolder,
    SaveLog,
    PickedSaveLog(Option<PathBuf>),
    RefreshHistory,
    OpenHistoryFolder(PathBuf),
    CheckSetup,
    RunSelfTest,
    CheckUpdates,
    OpenUpdateRelease,
    OpenDocs,
    SwitchDocKind(DocKind),
    SelectDocTopic(DocTopic),
    DocSearchChanged(String),
    DocNextMatch,
    DocLinkClicked(String),
    ConfirmModal,
    DismissModal,
    PollTick,
    AnimFrame,
}

pub struct AppState {
    pub root: PathBuf,
    pub catalog: Catalog,
    pub bloat_manifest: Option<BloatManifest>,

    pub active_page: Page,
    pub devices: Vec<String>,
    pub device: String,
    pub kinds: Vec<String>,
    pub kind: String,
    pub regions: Vec<String>,
    pub region: String,
    pub use_region_combo: bool,

    pub source_mode: usize, // 0=file, 1=url, 2=catalog
    pub ota_text: String,
    pub base_text: String,
    pub output_dir: String,
    pub bloat_dir: String,
    pub zip_output: bool,
    pub abl_choice: i32, // -1=unset, 1=yes, 0=no

    pub bloat_scanning: bool,
    pub bloat_ready: bool,
    pub bloat_required: bool,
    pub bloat_scan_gen: u64,
    pub bloat_scan_rx: Option<mpsc::Receiver<BloatScanResult>>,
    pub bloat_status_text: String,
    pub bloat_status_tone: i32, // 0=muted, 1=ready, 2=missing
    pub bloat_info_text: String,

    pub catalog_data: Option<CatalogData>,
    pub catalog_fetching: bool,
    pub catalog_fetch_gen: u64,
    pub catalog_fetch_rx: Option<mpsc::Receiver<CatalogFetchResult>>,
    pub catalog_status_text: String,
    pub ota_entries: Vec<CatalogEntry>,
    pub base_entries: Vec<CatalogEntry>,
    pub ota_choices: Vec<CatalogChoice>,
    pub base_choices: Vec<CatalogChoice>,
    pub ota_index: Option<usize>,
    pub base_index: Option<usize>,
    pub saved_ota_catalog_id: String,
    pub saved_base_catalog_id: String,
    pub resolved_links: HashMap<String, String>,

    pub update_checking: bool,
    pub update_info: Option<UpdateInfo>,
    pub update_status_text: String,
    pub update_rx: Option<mpsc::Receiver<Result<Option<UpdateInfo>, String>>>,

    pub active_task: Option<ActiveTask>,
    pub task_status: String,
    pub elapsed_text: String,
    pub progress_indeterminate: bool,
    pub progress_value: f32,
    pub step_states: [i32; 5],
    pub log_text: String,
    pub output_available: bool,

    pub history_rows: Vec<HistoryRow>,
    pub docs: DocState,
    pub doc_scroll_id: iced::widget::Id,
    pub modal: Option<ModalState>,
    pub dialog_open: bool,

    pub anim_phase: f32,
    pub anim_last: Instant,
    pub settings_dirty_at: Option<Instant>,
    pub free_space_cache: Option<(String, Instant, String)>,
}

pub fn region_display(code: &str) -> &'static str {
    match code {
        "GLO" => "Global",
        "EU" => "Europe",
        "IN" => "India",
        "NA" => "North America",
        "CN" => "China",
        _ => "Unknown",
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = (1024 * 1024 * 1024) as f64;
    const MIB: f64 = (1024 * 1024) as f64;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_elapsed(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s elapsed")
    } else {
        format!("{}m {:02}s elapsed", secs / 60, secs % 60)
    }
}

fn format_utc_timestamp(secs_since_epoch: u64) -> String {
    let days = (secs_since_epoch / 86_400) as i64;
    let sod = secs_since_epoch % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {:02}:{:02} UTC", sod / 3600, (sod % 3600) / 60)
}

pub fn resolve_root() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        let mut cur = exe.parent().map(Path::to_path_buf);
        while let Some(dir) = cur {
            if dir.join(".github/workflows/build_tools.yml").is_file() {
                return dir;
            }
            cur = dir.parent().map(Path::to_path_buf);
        }
    }
    if let Ok(cwd) = env::current_dir() {
        let mut cur = Some(cwd);
        while let Some(dir) = cur {
            if dir.join(".github/workflows/build_tools.yml").is_file() {
                return dir;
            }
            cur = dir.parent().map(Path::to_path_buf);
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn is_packaged_exe() -> bool {
    let worker_name = if cfg!(windows) {
        "FlasherBuilderWorker.exe"
    } else {
        "FlasherBuilderWorker"
    };
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .is_some_and(|dir| {
            dir.join(".github/workflows/build_tools.yml").is_file()
                && dir.join(worker_name).is_file()
        })
}

pub fn find_worker_exe(root: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "FlasherBuilderWorker.exe"
    } else {
        "FlasherBuilderWorker"
    };
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(name));
    }
    candidates.push(root.join(name));
    candidates.push(root.join("tools/flasher-worker/target/release").join(name));
    candidates.push(root.join("tools/flasher-worker/target/debug").join(name));
    candidates.into_iter().find(|p| p.is_file())
}

pub fn current_backend_label() -> &'static str {
    if cfg!(windows) {
        "Native Windows · DirectX 12"
    } else {
        "Native Linux · Vulkan"
    }
}

fn build_command_no_window(program: &Path) -> Command {
    let cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = cmd;
        cmd.creation_flags(0x0800_0000);
        cmd
    }
    #[cfg(not(windows))]
    {
        cmd
    }
}

fn entry_version_label(entry: &CatalogEntry) -> String {
    let mut label = entry.version.clone();
    if entry.is_latest.unwrap_or(false) {
        label.push_str("  (Latest)");
    }
    if let Some(patch) = &entry.security_patch
        && !patch.is_empty()
    {
        label.push_str(&format!("  ·  {patch}"));
    }
    label
}

pub fn parse_step_progress(line: &str) -> Option<usize> {
    let caps = STEP_PROGRESS_RE.captures(line)?;
    let step = caps.get(1)?.as_str().parse::<usize>().ok()?;
    (1..=5).contains(&step).then_some(step)
}

impl AppState {
    pub fn boot() -> (Self, Task<Message>) {
        let root = resolve_root();
        let mut state = Self::new(root).expect("Failed to load repository catalog");
        state.start_bloat_scan();
        state.start_update_check();
        state.refresh_history();
        (state, Task::none())
    }

    pub fn new(root: PathBuf) -> Result<Self, String> {
        let catalog = Catalog::load(&root).map_err(|e| e.to_string())?;
        let bloat_manifest = load_manifest(&root.join("bloat/assets-manifest.json")).ok();
        let saved = SavedSettings::load(&root);

        let devices = catalog.device_order.clone();
        let default_device = if !saved.device.is_empty() && devices.contains(&saved.device) {
            saved.device.clone()
        } else if devices.iter().any(|d| d == "Oneplus 13") {
            String::from("Oneplus 13")
        } else {
            devices.first().cloned().unwrap_or_default()
        };

        let kinds = catalog.types(&default_device);
        let default_kind = if !saved.kind.is_empty() && kinds.contains(&saved.kind) {
            saved.kind.clone()
        } else {
            kinds.first().cloned().unwrap_or_default()
        };

        let regions = catalog.regions(&default_device, &default_kind);
        let use_region_combo = regions.iter().any(|r| !REGION_ORDER.contains(&r.as_str()));
        let default_region = if !saved.region.is_empty() && regions.contains(&saved.region) {
            saved.region.clone()
        } else {
            regions.first().cloned().unwrap_or_default()
        };

        let source_mode = match saved.source_mode.as_str() {
            "url" => 1,
            "catalog" => 2,
            _ => 0,
        };

        let default_output = if !saved.output.is_empty() {
            saved.output.clone()
        } else {
            root.join("out").to_string_lossy().to_string()
        };
        let default_bloat = if !saved.bloat_dir.is_empty() {
            saved.bloat_dir.clone()
        } else {
            root.join("bloat").to_string_lossy().to_string()
        };

        let docs = DocState::load_root(&root);

        Ok(Self {
            root,
            catalog,
            bloat_manifest,
            active_page: Page::Setup,
            devices,
            device: default_device,
            kinds,
            kind: default_kind,
            regions,
            region: default_region,
            use_region_combo,
            source_mode,
            ota_text: saved.ota,
            base_text: saved.base,
            output_dir: default_output,
            bloat_dir: default_bloat,
            zip_output: saved.zip_output.unwrap_or(true),
            abl_choice: -1,
            bloat_scanning: false,
            bloat_ready: false,
            bloat_required: true,
            bloat_scan_gen: 0,
            bloat_scan_rx: None,
            bloat_status_text: String::from("Checking local files…"),
            bloat_status_tone: 0,
            bloat_info_text: String::from("For the selected device and region"),
            catalog_data: None,
            catalog_fetching: false,
            catalog_fetch_gen: 0,
            catalog_fetch_rx: None,
            catalog_status_text: String::from("Fetch OTA versions for this device and region."),
            ota_entries: Vec::new(),
            base_entries: Vec::new(),
            ota_choices: Vec::new(),
            base_choices: Vec::new(),
            ota_index: None,
            base_index: None,
            saved_ota_catalog_id: saved.ota_catalog_id,
            saved_base_catalog_id: saved.base_catalog_id,
            resolved_links: HashMap::new(),
            update_checking: false,
            update_info: None,
            update_status_text: String::from("Updates are checked automatically on launch."),
            update_rx: None,
            active_task: None,
            task_status: String::from("Ready when you are"),
            elapsed_text: String::from("No build running"),
            progress_indeterminate: false,
            progress_value: 0.0,
            step_states: [0; 5],
            log_text: String::new(),
            output_available: false,
            history_rows: Vec::new(),
            docs,
            doc_scroll_id: iced::widget::Id::new("doc_scroll"),
            modal: None,
            dialog_open: false,
            anim_phase: 0.0,
            anim_last: Instant::now(),
            settings_dirty_at: None,
            free_space_cache: None,
        })
    }

    pub fn device_code(&self) -> &str {
        self.catalog
            .devices
            .get(&self.device)
            .map(String::as_str)
            .unwrap_or(self.device.as_str())
    }

    pub fn needs_bloat(&self) -> bool {
        let Some(manifest) = &self.bloat_manifest else {
            return self.kind.contains("Regional");
        };
        selected_paths(
            manifest,
            self.device_code(),
            &self.kind,
            &self.region,
            false,
        )
        .map(|paths| !paths.is_empty())
        .unwrap_or_else(|_| self.kind.contains("Regional"))
    }

    pub fn requires_base(&self) -> bool {
        self.device == "Oneplus Ace 6"
            && self.kind == "SuperHybrid Flasher"
            && self.region == "IN"
    }

    pub fn requires_abl_choice(&self) -> bool {
        self.device_code() == "X9U"
    }

    pub fn is_busy(&self) -> bool {
        self.active_task.is_some()
    }

    pub fn is_animating(&self) -> bool {
        self.bloat_scanning || self.catalog_fetching || self.progress_indeterminate
    }

    pub fn selected_ota_entry(&self) -> Option<&CatalogEntry> {
        self.ota_index.and_then(|i| self.ota_entries.get(i))
    }

    pub fn selected_base_entry(&self) -> Option<&CatalogEntry> {
        self.base_index.and_then(|i| self.base_entries.get(i))
    }

    pub fn selected_ota_choice(&self) -> Option<CatalogChoice> {
        self.ota_index.and_then(|i| self.ota_choices.get(i)).cloned()
    }

    pub fn selected_base_choice(&self) -> Option<CatalogChoice> {
        self.base_index.and_then(|i| self.base_choices.get(i)).cloned()
    }

    pub fn effective_ota_source(&self) -> String {
        if self.source_mode == 2 {
            self.selected_ota_entry()
                .map(|e| e.source_url.clone())
                .unwrap_or_default()
        } else {
            clean_source(&self.ota_text)
        }
    }

    pub fn effective_base_source(&self) -> String {
        if !self.requires_base() {
            return String::new();
        }
        if self.source_mode == 2 {
            self.selected_base_entry()
                .map(|e| e.source_url.clone())
                .unwrap_or_default()
        } else {
            clean_source(&self.base_text)
        }
    }

    pub fn effective_bloat_dir(&self) -> PathBuf {
        let cleaned = clean_source(&self.bloat_dir);
        if cleaned.is_empty() {
            self.root.join("bloat")
        } else {
            PathBuf::from(cleaned)
        }
    }

    pub fn cached_free_space(&self) -> String {
        if let Some((_, _, ref label)) = self.free_space_cache {
            return label.clone();
        }
        disk_free_bytes(Path::new(&self.output_dir))
            .map(format_bytes)
            .unwrap_or_else(|_| String::from("Unknown"))
    }

    fn refresh_free_space_if_stale(&mut self) {
        let now = Instant::now();
        let fresh = self
            .free_space_cache
            .as_ref()
            .is_some_and(|(dir, at, _)| dir == &self.output_dir && now.duration_since(*at) < Duration::from_secs(5));
        if !fresh {
            let label = disk_free_bytes(Path::new(&self.output_dir))
                .map(format_bytes)
                .unwrap_or_else(|_| String::from("Unknown"));
            self.free_space_cache = Some((self.output_dir.clone(), now, label));
        }
    }

    pub fn script_info(&self) -> &str {
        self.catalog
            .builders
            .get(&(
                self.kind.clone(),
                self.device_code().to_string(),
                self.region.clone(),
            ))
            .map(String::as_str)
            .unwrap_or("—")
    }

    pub fn source_hint(&self) -> &'static str {
        if needs_matched_odm(&self.device, &self.kind, &self.region) {
            "Uses a OnePlus 15R full OTA and automatically matches an Ace 6T CN OTA with identical security patch."
        } else if self.requires_base() {
            "Requires both a OnePlus 15R IN OTA and an Ace 6 CN base OTA."
        } else if self.device_code() == "X9U" {
            "Use a full Find X9 Ultra ColorOS OTA package."
        } else {
            "Use a full OTA package. Incremental updates are not supported."
        }
    }

    pub fn format_entry_detail(&self, entry: &CatalogEntry, include_odm: bool) -> String {
        let mut parts = vec![format!("Version: {}", entry.version)];
        if let Some(m) = &entry.model
            && !m.is_empty()
        {
            parts.push(format!("Model: {m}"));
        }
        if let Some(sp) = &entry.security_patch
            && !sp.is_empty()
        {
            parts.push(format!("Patch: {sp}"));
        }
        if let Some(sz) = entry.size {
            parts.push(format!("Size: {}", format_bytes(sz)));
        }
        if include_odm
            && let Some(d) = &self.catalog_data
            && entry.device == "OP 15R"
            && let Ok(odm) = matching_odm(d, entry)
        {
            parts.push(format!("Matched Ace 6T CN ODM: {}", odm.version));
        }
        parts.join("   ·   ")
    }

    pub fn build_requirements_error(&self) -> Option<String> {
        if self.device.is_empty() || self.kind.is_empty() || self.region.is_empty() {
            return Some(String::from("Select a device, flasher type, and region first."));
        }
        if self.needs_bloat() && self.bloat_scanning {
            return Some(String::from(
                "Checking local bloat files. Wait for the check to finish.",
            ));
        }
        if self.needs_bloat() && !self.bloat_ready {
            return Some(String::from(
                "Regional bloat files are missing. Download them or choose the folder containing them before building.",
            ));
        }
        if self.source_mode == 2 {
            if self.selected_ota_entry().is_none() {
                return Some(String::from("Fetch and select an OTA version from the catalog."));
            }
            if self.requires_base() && self.selected_base_entry().is_none() {
                return Some(String::from(
                    "Fetch and select the Ace 6 CN base OTA version from the catalog.",
                ));
            }
            if needs_matched_odm(&self.device, &self.kind, &self.region)
                && let (Some(data), Some(entry)) =
                    (self.catalog_data.as_ref(), self.selected_ota_entry())
                && let Err(e) = matching_odm(data, entry)
            {
                return Some(e.to_string());
            }
        } else {
            let ota = self.effective_ota_source();
            if ota.is_empty() {
                return Some(String::from("Select an OTA ZIP file or enter a direct OTA URL."));
            }
            if self.source_mode == 0 && is_url(&ota) {
                return Some(String::from(
                    "Local file mode expects a .zip path. Switch to Download URL for links.",
                ));
            }
            if self.source_mode == 0 && !Path::new(&ota).is_file() {
                return Some(format!("OTA ZIP file not found: {ota}"));
            }
            if self.source_mode == 1 && !is_url(&ota) {
                return Some(String::from("Enter a valid http:// or https:// OTA URL."));
            }
            if self.requires_base() {
                let base = self.effective_base_source();
                if base.is_empty() {
                    return Some(String::from(
                        "OnePlus Ace 6 Indian SuperHybrid requires the Ace 6 CN base OTA source.",
                    ));
                }
                if self.source_mode == 0 && !Path::new(&base).is_file() {
                    return Some(format!("Base CN OTA ZIP file not found: {base}"));
                }
                if self.source_mode == 1 && !is_url(&base) {
                    return Some(String::from("Enter a valid http:// or https:// base OTA URL."));
                }
            }
        }
        if self.requires_abl_choice() && self.abl_choice == -1 {
            return Some(String::from(
                "Choose whether to include vulnerable ABL for Find X9 Ultra (Yes or No).",
            ));
        }
        None
    }

    fn save_settings(&mut self) {
        self.settings_dirty_at = None;
        let mode = match self.source_mode {
            1 => "url",
            2 => "catalog",
            _ => "file",
        };
        let settings = SavedSettings {
            device: self.device.clone(),
            kind: self.kind.clone(),
            region: self.region.clone(),
            source_mode: mode.to_string(),
            ota: self.ota_text.clone(),
            base: self.base_text.clone(),
            ota_catalog_id: self
                .selected_ota_entry()
                .map(|e| e.id.clone())
                .unwrap_or_default(),
            base_catalog_id: self
                .selected_base_entry()
                .map(|e| e.id.clone())
                .unwrap_or_default(),
            output: self.output_dir.clone(),
            bloat_dir: self.bloat_dir.clone(),
            zip_output: Some(self.zip_output),
        };
        settings.save(&self.root);
    }

    pub fn set_device(&mut self, dev: String) {
        if !self.devices.contains(&dev) {
            return;
        }
        self.device = dev;
        self.kinds = self.catalog.types(&self.device);
        if !self.kinds.contains(&self.kind) {
            self.kind = self.kinds.first().cloned().unwrap_or_default();
        }
        self.refresh_regions();
        self.abl_choice = -1;
        self.rebuild_catalog_lists();
        self.save_settings();
    }

    fn refresh_regions(&mut self) {
        self.regions = self.catalog.regions(&self.device, &self.kind);
        self.use_region_combo = self
            .regions
            .iter()
            .any(|r| !REGION_ORDER.contains(&r.as_str()));
        if !self.regions.contains(&self.region) {
            self.region = self.regions.first().cloned().unwrap_or_default();
        }
    }

    fn rebuild_catalog_lists(&mut self) {
        let Some(data) = &self.catalog_data else {
            self.ota_entries.clear();
            self.base_entries.clear();
            self.ota_choices.clear();
            self.base_choices.clear();
            self.ota_index = None;
            self.base_index = None;
            return;
        };
        let Ok(map) = targets(&self.device, &self.kind, &self.region) else {
            self.ota_entries.clear();
            self.base_entries.clear();
            self.ota_choices.clear();
            self.base_choices.clear();
            self.ota_index = None;
            self.base_index = None;
            return;
        };

        self.ota_entries = map
            .get("ota")
            .map(|(d, r)| releases_for(data, d, r))
            .unwrap_or_default();
        self.base_entries = map
            .get("base")
            .map(|(d, r)| releases_for(data, d, r))
            .unwrap_or_default();

        self.ota_choices = self
            .ota_entries
            .iter()
            .enumerate()
            .map(|(index, e)| CatalogChoice {
                index,
                id: e.id.clone(),
                label: entry_version_label(e),
            })
            .collect();
        self.base_choices = self
            .base_entries
            .iter()
            .enumerate()
            .map(|(index, e)| CatalogChoice {
                index,
                id: e.id.clone(),
                label: entry_version_label(e),
            })
            .collect();

        self.ota_index = self
            .ota_entries
            .iter()
            .position(|e| e.id == self.saved_ota_catalog_id)
            .or_else(|| (!self.ota_entries.is_empty()).then_some(0));
        self.base_index = self
            .base_entries
            .iter()
            .position(|e| e.id == self.saved_base_catalog_id)
            .or_else(|| (!self.base_entries.is_empty()).then_some(0));

        if self.ota_entries.is_empty() {
            self.catalog_status_text =
                String::from("No catalog OTAs listed for this device and region.");
        } else {
            let stale_note = if data._stale.unwrap_or(false) {
                " (cached)"
            } else {
                ""
            };
            self.catalog_status_text = format!(
                "{} OTA release(s) available{stale_note}.",
                self.ota_entries.len()
            );
        }
    }

    pub fn start_bloat_scan(&mut self) {
        self.bloat_required = self.needs_bloat();
        if !self.bloat_required {
            self.bloat_scanning = false;
            self.bloat_ready = true;
            self.bloat_status_text = String::from("Not required");
            self.bloat_status_tone = 1;
            self.bloat_info_text =
                String::from("No extra bloat images needed for this selection.");
            return;
        }
        let Some(manifest) = self.bloat_manifest.clone() else {
            self.bloat_scanning = false;
            self.bloat_ready = false;
            self.bloat_status_text = String::from("Manifest unavailable");
            self.bloat_status_tone = 2;
            self.bloat_info_text = String::from("bloat/assets-manifest.json could not be loaded.");
            return;
        };

        self.bloat_scan_gen = self.bloat_scan_gen.wrapping_add(1);
        let generation = self.bloat_scan_gen;
        let dir = self.effective_bloat_dir();
        let dev_code = self.device_code().to_string();
        let kind = self.kind.clone();
        let reg = self.region.clone();

        self.bloat_scanning = true;
        self.bloat_status_text = String::from("Scanning…");
        self.bloat_status_tone = 0;
        self.bloat_info_text = String::from("Verifying local bloat images…");

        let (tx, rx) = mpsc::channel();
        self.bloat_scan_rx = Some(rx);
        thread::spawn(move || {
            let cancel = CancelToken::new(None);
            let status = inspect_downloads_detailed(&manifest, &dir, &dev_code, &kind, &reg, &cancel)
                .map_err(|e| e.to_string());
            let _ = tx.send(BloatScanResult {
                generation,
                status,
            });
        });
    }

    pub fn start_catalog_fetch(&mut self, force: bool) {
        self.catalog_fetch_gen = self.catalog_fetch_gen.wrapping_add(1);
        let generation = self.catalog_fetch_gen;
        let cache_dir = self.root.join(".ota-catalog");
        let na = uses_na_api(&self.device, &self.region);
        self.catalog_fetching = true;
        self.catalog_status_text = String::from("Fetching OTA releases…");

        let (tx, rx) = mpsc::channel();
        self.catalog_fetch_rx = Some(rx);
        thread::spawn(move || {
            let data = load_catalog(&cache_dir, force, na).map_err(|e| e.to_string());
            let _ = tx.send(CatalogFetchResult { generation, data });
        });
    }

    pub fn start_update_check(&mut self) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        let root = self.root.clone();
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        thread::spawn(move || {
            let res = check_for_updates(&root, APP_VERSION).map_err(|e| e.to_string());
            let _ = tx.send(res);
        });
    }

    pub fn refresh_history(&mut self) {
        let out_dir = PathBuf::from(&self.output_dir);
        let Ok(entries) = fs::read_dir(&out_dir) else {
            self.history_rows.clear();
            return;
        };
        let mut records: Vec<(SystemTime, HistoryRow)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if name.starts_with('.') {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            let created = modified
                .duration_since(UNIX_EPOCH)
                .map(|d| format_utc_timestamp(d.as_secs()))
                .unwrap_or_else(|_| String::from("Unknown"));

            let manifest = path.join("build-manifest.json");
            let mut region = String::from("—");
            let mut version = String::from("—");
            if let Ok(raw) = fs::read_to_string(&manifest)
                && let Ok(val) = serde_json::from_str::<Value>(&raw)
            {
                if let Some(r) = val.get("region").and_then(Value::as_str) {
                    region = r.to_string();
                }
                if let Some(v) = val
                    .get("ota_version")
                    .or_else(|| val.get("version"))
                    .and_then(Value::as_str)
                {
                    version = v.to_string();
                }
            }
            records.push((
                modified,
                HistoryRow {
                    title: name,
                    region,
                    version,
                    created,
                    folder: path,
                },
            ));
        }
        records.sort_by_key(|a| std::cmp::Reverse(a.0));
        self.history_rows = records.into_iter().map(|(_, r)| r).collect();
    }

    fn launch_worker(&mut self, kind: TaskKind, mut args: Vec<String>, status: &str) {
        self.output_available = true;
        self.active_page = Page::Output;
        self.task_status = status.to_string();
        self.progress_indeterminate = true;
        self.progress_value = 0.0;
        self.elapsed_text = String::from("0s elapsed");
        self.step_states = [0; 5];
        self.log_text.clear();

        let Some(worker) = find_worker_exe(&self.root) else {
            self.progress_indeterminate = false;
            self.task_status = String::from("Failed to start");
            self.modal = Some(ModalState::Alert {
                title: String::from("Worker not found"),
                body: String::from("FlasherBuilderWorker binary could not be located."),
            });
            return;
        };

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let cancel_file = env::temp_dir().join(format!(
            "flasher-cancel-{}-{nonce}.flag",
            std::process::id()
        ));
        if matches!(
            kind,
            TaskKind::Build | TaskKind::DownloadBloat | TaskKind::DownloadOta(_)
        ) {
            args.push(String::from("--cancel"));
            args.push(cancel_file.to_string_lossy().to_string());
        }

        let mut cmd = build_command_no_window(&worker);
        cmd.arg("--repo")
            .arg(&self.root)
            .args(&args)
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.progress_indeterminate = false;
                self.task_status = String::from("Failed to start");
                self.modal = Some(ModalState::Alert {
                    title: String::from("Could not start task"),
                    body: format!("Failed to start FlasherBuilderWorker: {e}"),
                });
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else { return };
        let Some(stderr) = child.stderr.take() else { return };
        let shared_child = Arc::new(Mutex::new(Some(child)));
        let child_for_wait = Arc::clone(&shared_child);
        let (tx, rx) = mpsc::channel();
        let tx_err = tx.clone();

        let err_handle = thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(std::result::Result::ok) {
                let _ = tx_err.send(TaskEvent::Line(line));
            }
        });

        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(std::result::Result::ok) {
                let _ = tx.send(TaskEvent::Line(line));
            }
            let _ = err_handle.join();
            let code = child_for_wait
                .lock()
                .ok()
                .and_then(|mut guard| guard.as_mut().and_then(|c| c.wait().ok()))
                .and_then(|st| st.code())
                .unwrap_or(1);
            let _ = tx.send(TaskEvent::Finished(code));
        });

        self.active_task = Some(ActiveTask {
            kind,
            child: shared_child,
            cancel_file,
            cancel_requested: false,
            started_at: Instant::now(),
            rx,
            result_payload: None,
            ota_result_payload: None,
            bloat_result_payload: None,
            error_lines: Vec::new(),
        });
    }

    fn handle_worker_line(&mut self, raw_line: &str) {
        let clean = redact_output(raw_line);
        if let Some(json_str) = clean.strip_prefix("@@RESULT ") {
            if let Ok(val) = serde_json::from_str::<Value>(json_str)
                && let Some(task) = &mut self.active_task
            {
                task.result_payload = Some(val);
            }
            return;
        }
        if let Some(json_str) = clean.strip_prefix("@@OTA_RESULT ") {
            if let Ok(val) = serde_json::from_str::<Value>(json_str)
                && let Some(task) = &mut self.active_task
            {
                task.ota_result_payload = Some(val);
            }
            return;
        }
        if let Some(json_str) = clean.strip_prefix("@@BLOAT_RESULT ") {
            if let Ok(val) = serde_json::from_str::<Value>(json_str)
                && let Some(task) = &mut self.active_task
            {
                task.bloat_result_payload = Some(val);
            }
            return;
        }

        if let Some(step) = parse_step_progress(&clean) {
            for (i, st) in self.step_states.iter_mut().enumerate() {
                let n = i + 1;
                *st = if n < step { 2 } else if n == step { 1 } else { 0 };
            }
            self.progress_indeterminate = false;
            self.progress_value = step as f32 / 5.0;
        }

        if (clean.starts_with("ERROR:") || clean.starts_with("error:"))
            && let Some(task) = &mut self.active_task
        {
            task.error_lines.push(clean.clone());
        }

        if !self.log_text.is_empty() {
            self.log_text.push('\n');
        }
        self.log_text.push_str(&clean);
        if self.log_text.len() > MAX_LOG_CHARS {
            let trim_at = self.log_text.len() - MAX_LOG_CHARS;
            if let Some(nl) = self.log_text[trim_at..].find('\n') {
                self.log_text = format!("…\n{}", &self.log_text[trim_at + nl + 1..]);
            }
        }
    }

    fn finish_worker_task(&mut self, code: i32) {
        let Some(task) = self.active_task.take() else {
            return;
        };
        let _ = fs::remove_file(&task.cancel_file);
        let secs = task.started_at.elapsed().as_secs();
        self.progress_indeterminate = false;
        self.elapsed_text = format!("Finished in {secs}s");

        if task.cancel_requested {
            self.task_status = String::from("Cancelled");
            return;
        }

        if code != 0 {
            self.task_status = String::from("Failed");
            let msg = task
                .error_lines
                .last()
                .cloned()
                .unwrap_or_else(|| format!("Task exited with code {code}. Check Build output for details."));
            self.modal = Some(ModalState::Alert {
                title: String::from("Task failed"),
                body: msg,
            });
            return;
        }

        self.progress_value = 1.0;
        match task.kind {
            TaskKind::Build => {
                self.step_states = [2; 5];
                self.task_status = String::from("Package built successfully");
                if let Some(res) = task.result_payload
                    && let Some(folder) = res
                        .get("job")
                        .or_else(|| res.get("folder"))
                        .and_then(Value::as_str)
                    && let Some((parent, _)) = folder.rsplit_once(std::path::MAIN_SEPARATOR)
                {
                    self.output_dir = parent.to_string();
                }
                self.refresh_history();
            }
            TaskKind::DownloadBloat => {
                self.task_status = String::from("Bloat files downloaded");
                self.start_bloat_scan();
                self.active_page = Page::Setup;
            }
            TaskKind::DownloadOta(is_base) => {
                self.task_status = String::from("OTA download complete");
                if let Some(res) = task.ota_result_payload
                    && let Some(path) = res
                        .get("file")
                        .or_else(|| res.get("path"))
                        .and_then(Value::as_str)
                {
                    if is_base {
                        self.base_text = path.to_string();
                    } else {
                        self.ota_text = path.to_string();
                        self.source_mode = 0;
                    }
                    self.save_settings();
                }
                self.active_page = Page::Setup;
            }
            TaskKind::CheckSetup => {
                self.task_status = String::from("Environment check passed");
            }
            TaskKind::SelfTest => {
                self.task_status = String::from("Self-test passed");
            }
        }
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Navigate(page) => {
                self.active_page = page;
                if page == Page::History {
                    self.refresh_history();
                }
                self.refresh_free_space_if_stale();
            }
            Message::SelectDevice(dev) => {
                self.set_device(dev);
                self.start_bloat_scan();
            }
            Message::SelectKind(kind) => {
                if self.kinds.contains(&kind) {
                    self.kind = kind;
                    self.refresh_regions();
                    self.rebuild_catalog_lists();
                    self.save_settings();
                    self.start_bloat_scan();
                }
            }
            Message::SelectRegion(reg) => {
                if self.regions.contains(&reg) {
                    self.region = reg;
                    self.rebuild_catalog_lists();
                    self.save_settings();
                    self.start_bloat_scan();
                }
            }
            Message::SelectSourceMode(mode) => {
                self.source_mode = mode;
                self.save_settings();
                if mode == 2 && self.catalog_data.is_none() && !self.catalog_fetching {
                    self.start_catalog_fetch(false);
                }
            }
            Message::OtaTextChanged(t) => {
                self.ota_text = t;
                self.settings_dirty_at = Some(Instant::now());
            }
            Message::BaseTextChanged(t) => {
                self.base_text = t;
                self.settings_dirty_at = Some(Instant::now());
            }
            Message::BrowseOta => {
                if self.dialog_open {
                    return Task::none();
                }
                self.dialog_open = true;
                let initial = PathBuf::from(&self.ota_text)
                    .parent()
                    .filter(|p| p.is_dir())
                    .map(Path::to_path_buf);
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Choose full OTA ZIP")
                            .add_filter("OTA ZIP archive", &["zip"]);
                        if let Some(dir) = initial {
                            dlg = dlg.set_directory(dir);
                        }
                        dlg.pick_file().await.map(|f| f.path().to_path_buf())
                    },
                    Message::PickedOtaFile,
                );
            }
            Message::PickedOtaFile(opt) => {
                self.dialog_open = false;
                if let Some(file) = opt {
                    self.ota_text = file.to_string_lossy().to_string();
                    self.source_mode = 0;
                    self.save_settings();
                }
            }
            Message::BrowseBase => {
                if self.dialog_open {
                    return Task::none();
                }
                self.dialog_open = true;
                let initial = PathBuf::from(&self.base_text)
                    .parent()
                    .filter(|p| p.is_dir())
                    .map(Path::to_path_buf);
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Choose Ace 6 CN base OTA ZIP")
                            .add_filter("Base CN OTA ZIP", &["zip"]);
                        if let Some(dir) = initial {
                            dlg = dlg.set_directory(dir);
                        }
                        dlg.pick_file().await.map(|f| f.path().to_path_buf())
                    },
                    Message::PickedBaseFile,
                );
            }
            Message::PickedBaseFile(opt) => {
                self.dialog_open = false;
                if let Some(file) = opt {
                    self.base_text = file.to_string_lossy().to_string();
                    self.save_settings();
                }
            }
            Message::FetchCatalog => {
                self.start_catalog_fetch(true);
            }
            Message::SelectOtaChoice(choice) => {
                self.ota_index = Some(choice.index);
                self.saved_ota_catalog_id = choice.id;
                self.save_settings();
            }
            Message::SelectBaseChoice(choice) => {
                self.base_index = Some(choice.index);
                self.saved_base_catalog_id = choice.id;
                self.save_settings();
            }
            Message::DownloadOta(is_base) => {
                if self.dialog_open {
                    return Task::none();
                }
                let entry_opt = if is_base {
                    self.selected_base_entry().cloned()
                } else {
                    self.selected_ota_entry().cloned()
                };
                let Some(entry) = entry_opt else {
                    self.modal = Some(ModalState::Alert {
                        title: String::from("No OTA selected"),
                        body: String::from("Select an OTA version first."),
                    });
                    return Task::none();
                };
                self.dialog_open = true;
                let default_name = format!(
                    "{}-{}-{}.zip",
                    entry.device.replace(' ', "_"),
                    entry.region,
                    entry.version.replace(' ', "_")
                );
                let entry_id = entry.id;
                let initial = PathBuf::from(&self.output_dir);
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Save downloaded OTA archive")
                            .set_file_name(&default_name)
                            .add_filter("ZIP archive", &["zip"]);
                        if initial.is_dir() {
                            dlg = dlg.set_directory(initial);
                        }
                        dlg.save_file().await.map(|f| f.path().to_path_buf())
                    },
                    move |path| Message::PickedSaveOta {
                        is_base,
                        entry_id: entry_id.clone(),
                        path,
                    },
                );
            }
            Message::PickedSaveOta {
                is_base,
                entry_id,
                path,
            } => {
                self.dialog_open = false;
                if let Some(dest) = path {
                    let args = vec![
                        String::from("--download-ota"),
                        String::from("--device"),
                        self.device.clone(),
                        String::from("--kind"),
                        self.kind.clone(),
                        String::from("--region"),
                        self.region.clone(),
                        String::from("--download-role"),
                        String::from(if is_base { "base" } else { "ota" }),
                        String::from("--download-path"),
                        dest.to_string_lossy().to_string(),
                        String::from(if is_base {
                            "--base-catalog-id"
                        } else {
                            "--ota-catalog-id"
                        }),
                        entry_id,
                    ];
                    self.launch_worker(
                        TaskKind::DownloadOta(is_base),
                        args,
                        "Downloading OTA package…",
                    );
                }
            }
            Message::CopyOtaLink(is_base) => {
                let entry_opt = if is_base {
                    self.selected_base_entry().cloned()
                } else {
                    self.selected_ota_entry().cloned()
                };
                if let Some(entry) = entry_opt {
                    let resolved = if let Some(cached) = self.resolved_links.get(&entry.id) {
                        Ok(cached.clone())
                    } else {
                        resolve_link(&entry).map_err(|e| e.to_string())
                    };
                    match resolved {
                        Ok(url) => {
                            self.resolved_links.insert(entry.id, url.clone());
                            if let Ok(mut clip) = arboard::Clipboard::new() {
                                let _ = clip.set_text(url);
                                self.catalog_status_text =
                                    String::from("Download link copied to clipboard.");
                            }
                        }
                        Err(err) => {
                            self.modal = Some(ModalState::Alert {
                                title: String::from("Could not resolve link"),
                                body: err,
                            });
                        }
                    }
                }
            }
            Message::OpenBloatFolder => {
                let dir = self.effective_bloat_dir();
                let _ = fs::create_dir_all(&dir);
                let _ = open::that(&dir);
            }
            Message::RecheckBloat => {
                self.start_bloat_scan();
            }
            Message::ChooseBloatFolder => {
                if self.dialog_open {
                    return Task::none();
                }
                self.dialog_open = true;
                let initial = self.effective_bloat_dir();
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new().set_title("Choose bloat folder");
                        if initial.is_dir() {
                            dlg = dlg.set_directory(initial);
                        }
                        dlg.pick_folder().await.map(|f| f.path().to_path_buf())
                    },
                    Message::PickedBloatFolder,
                );
            }
            Message::PickedBloatFolder(opt) => {
                self.dialog_open = false;
                if let Some(dir) = opt {
                    self.bloat_dir = dir.to_string_lossy().to_string();
                    self.save_settings();
                    self.start_bloat_scan();
                }
            }
            Message::DownloadBloat => {
                let dir = self.effective_bloat_dir();
                let args = vec![
                    String::from("--download-bloat"),
                    String::from("--device"),
                    self.device.clone(),
                    String::from("--kind"),
                    self.kind.clone(),
                    String::from("--region"),
                    self.region.clone(),
                    String::from("--bloat-dir"),
                    dir.to_string_lossy().to_string(),
                ];
                self.launch_worker(
                    TaskKind::DownloadBloat,
                    args,
                    "Downloading regional bloat files…",
                );
            }
            Message::DeleteBloat => {
                if let Some(manifest) = &self.bloat_manifest {
                    let dir = self.effective_bloat_dir();
                    let dev_code = self.device_code().to_string();
                    match plan_deletion(manifest, &dir, &dev_code, &self.kind, &self.region) {
                        Ok(plan) => {
                            let count = plan.files.len() + plan.cache.len();
                            if count == 0 {
                                self.modal = Some(ModalState::Alert {
                                    title: String::from("Nothing to delete"),
                                    body: String::from("No local bloat files were found for this device and region."),
                                });
                            } else {
                                let sz = format_bytes(plan.bytes);
                                self.modal = Some(ModalState::ConfirmDeleteBloat {
                                    title: String::from("Delete downloaded bloat?"),
                                    body: format!(
                                        "Remove {count} bloat/cache file(s) ({sz}) for {} ({})?",
                                        self.device, self.region
                                    ),
                                    plan: Arc::new(plan),
                                });
                            }
                        }
                        Err(e) => {
                            self.modal = Some(ModalState::Alert {
                                title: String::from("Cannot delete bloat"),
                                body: e.to_string(),
                            });
                        }
                    }
                }
            }
            Message::SelectAbl(choice) => {
                self.abl_choice = choice;
            }
            Message::OutputDirChanged(dir) => {
                self.output_dir = dir;
                self.free_space_cache = None;
                self.settings_dirty_at = Some(Instant::now());
            }
            Message::BrowseOutput => {
                if self.dialog_open {
                    return Task::none();
                }
                self.dialog_open = true;
                let initial = PathBuf::from(&self.output_dir);
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new().set_title("Choose output folder");
                        if initial.is_dir() {
                            dlg = dlg.set_directory(initial);
                        }
                        dlg.pick_folder().await.map(|f| f.path().to_path_buf())
                    },
                    Message::PickedOutputDir,
                );
            }
            Message::PickedOutputDir(opt) => {
                self.dialog_open = false;
                if let Some(dir) = opt {
                    self.output_dir = dir.to_string_lossy().to_string();
                    self.free_space_cache = None;
                    self.save_settings();
                }
            }
            Message::ToggleZip(checked) => {
                self.zip_output = checked;
                self.save_settings();
            }
            Message::BuildPackage => {
                if let Some(err) = self.build_requirements_error() {
                    self.modal = Some(ModalState::Alert {
                        title: String::from("Cannot start build"),
                        body: err,
                    });
                    return Task::none();
                }
                self.save_settings();
                let mut args = vec![
                    String::from("--device"),
                    self.device.clone(),
                    String::from("--kind"),
                    self.kind.clone(),
                    String::from("--region"),
                    self.region.clone(),
                    String::from("--output"),
                    self.output_dir.clone(),
                    String::from("--bloat-dir"),
                    self.effective_bloat_dir().to_string_lossy().to_string(),
                ];
                if self.source_mode == 2 {
                    if let Some(entry) = self.selected_ota_entry() {
                        args.push(String::from("--ota-catalog-id"));
                        args.push(entry.id.clone());
                    }
                    if self.requires_base()
                        && let Some(base) = self.selected_base_entry()
                    {
                        args.push(String::from("--base-catalog-id"));
                        args.push(base.id.clone());
                    }
                } else {
                    args.push(String::from("--ota"));
                    args.push(self.effective_ota_source());
                    if self.requires_base() {
                        args.push(String::from("--base"));
                        args.push(self.effective_base_source());
                    }
                }
                if !self.zip_output {
                    args.push(String::from("--no-zip"));
                }
                if self.requires_abl_choice() {
                    args.push(if self.abl_choice == 1 {
                        String::from("--vulnerable-abl")
                    } else {
                        String::from("--stock-abl")
                    });
                }
                self.launch_worker(TaskKind::Build, args, "Building package…");
            }
            Message::CancelTask => {
                if self.active_task.is_some() {
                    self.modal = Some(ModalState::ConfirmCancelTask);
                }
            }
            Message::OpenOutputFolder => {
                let dir = PathBuf::from(&self.output_dir);
                let _ = fs::create_dir_all(&dir);
                let _ = open::that(&dir);
            }
            Message::SaveLog => {
                if self.dialog_open {
                    return Task::none();
                }
                self.dialog_open = true;
                let initial = PathBuf::from(&self.output_dir);
                return Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Save build log")
                            .set_file_name("flasher-build-log.txt")
                            .add_filter("Log file", &["txt", "log"]);
                        if initial.is_dir() {
                            dlg = dlg.set_directory(initial);
                        }
                        dlg.save_file().await.map(|f| f.path().to_path_buf())
                    },
                    Message::PickedSaveLog,
                );
            }
            Message::PickedSaveLog(opt) => {
                self.dialog_open = false;
                if let Some(dest) = opt
                    && let Err(e) = fs::write(&dest, &self.log_text)
                {
                    self.modal = Some(ModalState::Alert {
                        title: String::from("Could not save log"),
                        body: e.to_string(),
                    });
                }
            }
            Message::RefreshHistory => {
                self.refresh_history();
            }
            Message::OpenHistoryFolder(folder) => {
                if folder.exists() {
                    let _ = open::that(&folder);
                }
            }
            Message::CheckSetup => {
                self.launch_worker(
                    TaskKind::CheckSetup,
                    vec![String::from("--check")],
                    "Checking environment tools…",
                );
            }
            Message::RunSelfTest => {
                self.launch_worker(
                    TaskKind::SelfTest,
                    vec![String::from("--self-test")],
                    "Running built-in verification…",
                );
            }
            Message::CheckUpdates => {
                self.update_status_text = String::from("Checking GitHub releases…");
                self.start_update_check();
            }
            Message::OpenUpdateRelease => {
                let target = self
                    .update_info
                    .as_ref()
                    .map(|u| u.url.as_str())
                    .unwrap_or("https://github.com/syedinsaf/Flasher_Builder/releases");
                let _ = open::that(target);
            }
            Message::OpenDocs => {
                self.active_page = Page::Docs;
                self.docs.open_kind(&self.root, DocKind::Guide);
                return operation::snap_to(self.doc_scroll_id.clone(), RelativeOffset::START);
            }
            Message::SwitchDocKind(kind) => {
                self.docs.open_kind(&self.root, kind);
                return operation::snap_to(self.doc_scroll_id.clone(), RelativeOffset::START);
            }
            Message::SelectDocTopic(topic) => {
                let offset = topic.rel_offset;
                self.docs.selected_topic = Some(topic);
                return operation::snap_to(
                    self.doc_scroll_id.clone(),
                    RelativeOffset {
                        x: None,
                        y: Some(offset),
                    },
                );
            }
            Message::DocSearchChanged(query) => {
                if let Some(offset) = self.docs.update_search(&query) {
                    return operation::snap_to(
                        self.doc_scroll_id.clone(),
                        RelativeOffset {
                            x: None,
                            y: Some(offset),
                        },
                    );
                }
            }
            Message::DocNextMatch => {
                if let Some(offset) = self.docs.next_match() {
                    return operation::snap_to(
                        self.doc_scroll_id.clone(),
                        RelativeOffset {
                            x: None,
                            y: Some(offset),
                        },
                    );
                }
            }
            Message::DocLinkClicked(raw) => {
                if let Ok(parsed) = Url::parse(&raw)
                    && matches!(parsed.scheme(), "http" | "https")
                {
                    let _ = open::that(&raw);
                    return Task::none();
                }
                if raw.starts_with('#') {
                    if let Some(offset) = self.docs.find_anchor_offset(&raw) {
                        return operation::snap_to(
                            self.doc_scroll_id.clone(),
                            RelativeOffset {
                                x: None,
                                y: Some(offset),
                            },
                        );
                    }
                    return Task::none();
                }
                let (rel, frag) = match raw.split_once('#') {
                    Some((a, b)) => (a, Some(b)),
                    None => (raw.as_str(), None),
                };
                let base_dir = self
                    .docs
                    .current_path
                    .parent()
                    .unwrap_or(&self.root)
                    .to_path_buf();
                let candidate = base_dir.join(rel);
                let fallback = self.root.join(rel);
                let target_path = if candidate.is_file() {
                    candidate
                } else {
                    fallback
                };
                if target_path.starts_with(&self.root)
                    && target_path.is_file()
                    && target_path.extension().and_then(|e| e.to_str()) == Some("md")
                    && self.docs.open_path(&target_path)
                {
                    let offset = frag
                        .and_then(|f| self.docs.find_anchor_offset(f))
                        .unwrap_or(0.0);
                    return operation::snap_to(
                        self.doc_scroll_id.clone(),
                        RelativeOffset {
                            x: None,
                            y: Some(offset),
                        },
                    );
                }
                let _ = open::that(DOCUMENTATION_URL);
            }
            Message::ConfirmModal => {
                let Some(modal) = self.modal.take() else {
                    return Task::none();
                };
                match modal {
                    ModalState::Alert { .. } => {}
                    ModalState::ConfirmDeleteBloat { plan, .. } => {
                        if let Err(e) = delete_bloat(&plan) {
                            self.modal = Some(ModalState::Alert {
                                title: String::from("Delete failed"),
                                body: e.to_string(),
                            });
                        }
                        self.start_bloat_scan();
                    }
                    ModalState::ConfirmCancelTask => {
                        if let Some(task) = &mut self.active_task {
                            task.cancel_requested = true;
                            let _ = fs::write(&task.cancel_file, b"cancel");
                            if let Ok(mut guard) = task.child.lock()
                                && let Some(child) = guard.as_mut()
                            {
                                terminate_child_tree(child);
                            }
                        }
                    }
                }
            }
            Message::DismissModal => {
                self.modal = None;
            }
            Message::PollTick => {
                if let Some(at) = self.settings_dirty_at
                    && at.elapsed() >= Duration::from_millis(400)
                {
                    self.save_settings();
                }

                // 1. Poll bloat scan
                let bloat_done = self
                    .bloat_scan_rx
                    .as_ref()
                    .and_then(|rx| {
                        let mut last = None;
                        while let Ok(m) = rx.try_recv() {
                            last = Some(m);
                        }
                        last
                    });
                if let Some(msg) = bloat_done {
                    self.bloat_scan_rx = None;
                    if msg.generation == self.bloat_scan_gen {
                        self.bloat_scanning = false;
                        match msg.status {
                            Ok(status) => {
                                self.bloat_required = status.total > 0;
                                self.bloat_ready = status.total == 0 || status.ready;
                                if status.total == 0 {
                                    self.bloat_status_text = String::from("Not required");
                                    self.bloat_status_tone = 1;
                                    self.bloat_info_text = String::from(
                                        "No extra bloat images needed for this selection.",
                                    );
                                } else if status.ready {
                                    self.bloat_status_text = String::from("Already downloaded");
                                    self.bloat_status_tone = 1;
                                    self.bloat_info_text = format!(
                                        "{}/{} verified image(s) ({})",
                                        status.downloaded,
                                        status.total,
                                        format_bytes(status.bytes),
                                    );
                                } else {
                                    self.bloat_status_text = format!(
                                        "Missing ({}/{})",
                                        status.downloaded, status.total
                                    );
                                    self.bloat_status_tone = 2;
                                    self.bloat_info_text = format!(
                                        "{} verified ({} total) — download bloat or choose folder",
                                        status.downloaded,
                                        format_bytes(status.bytes),
                                    );
                                }
                            }
                            Err(e) => {
                                self.bloat_ready = false;
                                self.bloat_status_text = String::from("Scan failed");
                                self.bloat_status_tone = 2;
                                self.bloat_info_text = e;
                            }
                        }
                    }
                }

                // 2. Poll OTA catalog fetch
                let cat_done = self
                    .catalog_fetch_rx
                    .as_ref()
                    .and_then(|rx| rx.try_recv().ok());
                if let Some(msg) = cat_done {
                    self.catalog_fetch_rx = None;
                    if msg.generation == self.catalog_fetch_gen {
                        self.catalog_fetching = false;
                        match msg.data {
                            Ok(data) => {
                                self.catalog_data = Some(data);
                                self.rebuild_catalog_lists();
                            }
                            Err(e) => {
                                self.catalog_status_text = e;
                            }
                        }
                    }
                }

                // 3. Poll update check
                let upd_done = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok());
                if let Some(res) = upd_done {
                    self.update_rx = None;
                    self.update_checking = false;
                    match res {
                        Ok(Some(info)) => {
                            self.update_status_text = format!(
                                "Release {} ({}) is ready to download.",
                                info.version, info.asset
                            );
                            self.update_info = Some(info);
                        }
                        Ok(None) => {
                            self.update_status_text =
                                format!("You are up to date (v{APP_VERSION}).");
                        }
                        Err(e) => {
                            self.update_status_text = e;
                        }
                    }
                }

                // 4. Poll active worker task
                let mut events = Vec::new();
                let mut elapsed_now = None;
                if let Some(task) = &self.active_task {
                    while let Ok(ev) = task.rx.try_recv() {
                        events.push(ev);
                    }
                    elapsed_now = Some(task.started_at.elapsed().as_secs());
                }
                if let Some(secs) = elapsed_now {
                    self.elapsed_text = format_elapsed(secs);
                }
                let mut finish_code = None;
                for ev in events {
                    match ev {
                        TaskEvent::Line(line) => self.handle_worker_line(&line),
                        TaskEvent::Finished(code) => finish_code = Some(code),
                    }
                }
                if let Some(code) = finish_code {
                    self.finish_worker_task(code);
                }
            }
            Message::AnimFrame => {
                let dt = self.anim_last.elapsed().as_secs_f32().clamp(0.0, 0.1);
                self.anim_last = Instant::now();
                self.anim_phase = (self.anim_phase + dt * 1.35) % 1.0;
            }
        }
        Task::none()
    }
}

pub fn run_smoke_test(output_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
    let root = resolve_root();
    let mut state = AppState::new(root.clone())?;

    let doc_ok = !state.docs.content.items().is_empty() && !state.docs.topics.is_empty();

    let mut x9u_req_ok = false;
    if let Some(x9u_name) = state
        .devices
        .iter()
        .find(|d| state.catalog.devices.get(*d).map(String::as_str) == Some("X9U"))
        .cloned()
    {
        state.set_device(x9u_name);
        state.bloat_scanning = false;
        state.bloat_ready = true;
        state.source_mode = 1;
        state.ota_text = String::from("https://example.com/x9u-ota.zip");
        state.abl_choice = -1;
        let blocked = state.build_requirements_error().is_some();
        state.abl_choice = 1;
        let allowed = state.build_requirements_error().is_none();
        x9u_req_ok = blocked && allowed;
    }

    let worker = find_worker_exe(&root)
        .ok_or_else(|| String::from("FlasherBuilderWorker binary not found for smoke test."))?;
    let output = build_command_no_window(&worker)
        .arg("--repo")
        .arg(&root)
        .arg("--self-test")
        .current_dir(&root)
        .output()
        .map_err(|e| format!("Failed to invoke worker self-test: {e}"))?;

    let mut log = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.is_empty() {
        log.push_str(&stderr);
    }
    fs::write(output_dir.join("qt-smoke-test.log"), &log).map_err(|e| e.to_string())?;

    let worker_passed = output.status.success() && log.contains("SELF-TEST PASSED");
    let passed = doc_ok && x9u_req_ok && worker_passed;

    let report = json!({
        "passed": passed,
        "frozen": is_packaged_exe(),
        "app_version": APP_VERSION,
        "backend": current_backend_label(),
        "architecture": env::consts::ARCH,
        "documentation_in_app": doc_ok,
        "x9u_abl_choice_required": x9u_req_ok,
        "worker_self_test_passed": worker_passed,
        "combinations": state.catalog.builders.len(),
    });
    fs::write(
        output_dir.join("qt-smoke-test.json"),
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;

    if passed {
        Ok(())
    } else {
        Err(format!(
            "Smoke test failed (doc_ok={doc_ok}, x9u_req_ok={x9u_req_ok}, worker_passed={worker_passed})"
        ))
    }
}
