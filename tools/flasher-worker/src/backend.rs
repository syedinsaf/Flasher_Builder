use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Local;
use md5::Md5;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::bloat::{bloat_folder, inspect_downloads, load_manifest, materialize};
use crate::error::{
    CancelToken, Logger, Result, WorkerError, canonicalize_clean, copy_chunked, disk_free_bytes,
    hex_lower, remove_dir_all_if_exists, replace_file, sha256_file,
};
use crate::http::{DownloadOptions, checked_call, download_url, executable};
use crate::layout::{Catalog, image_folder, tool_path};
use crate::ota_catalog::{
    CatalogData, CatalogEntry, find_release, load_catalog, matching_odm, needs_matched_odm,
    patch_date, release_from_metadata, resolve_link, targets,
};
use crate::payload::verify_full_payload;
use crate::pipeline::{build_images, copy_tree, extract, replace_crlf, stage};
use crate::remote_zip::ota_metadata;
use crate::zip_read::ZipReader;

pub const GIB: u64 = 1024 * 1024 * 1024;
pub const X9U_ABL_SHA256: &str = "4ad7f1db0c92f0a358e28bf18170a20533011299827d8d9a25cffd2218f1415d";

#[derive(Clone, Debug)]
pub struct WorkerArgs {
    pub repo: PathBuf,
    pub check: bool,
    pub self_test: bool,
    pub download_bloat: bool,
    pub download_ota: bool,
    pub download_role: String,
    pub download_path: String,
    pub ota_catalog_id: String,
    pub base_catalog_id: String,
    pub bloat_dir: String,
    pub device: String,
    pub kind: String,
    pub region: String,
    pub ota: String,
    pub base: String,
    pub output: PathBuf,
    pub no_zip: bool,
    pub vulnerable_abl: Option<bool>,
    pub cancel: Option<PathBuf>,
    pub fixture: bool,
}

impl WorkerArgs {
    pub fn default_with_root(root: &Path) -> Self {
        Self {
            repo: root.to_path_buf(),
            check: false,
            self_test: false,
            download_bloat: false,
            download_ota: false,
            download_role: String::from("ota"),
            download_path: String::new(),
            ota_catalog_id: String::new(),
            base_catalog_id: String::new(),
            bloat_dir: String::new(),
            device: String::from("Oneplus 13"),
            kind: String::from("SuperHybrid Flasher"),
            region: String::from("GLO"),
            ota: String::new(),
            base: String::new(),
            output: root.join("builds"),
            no_zip: false,
            vulnerable_abl: None,
            cancel: None,
            fixture: false,
        }
    }
}

pub fn clean_source(value: &str) -> String {
    value
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .replace("\\u0026", "&")
}

pub fn is_url(source: &str) -> bool {
    Url::parse(source)
        .map(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or(false)
}

pub fn validate_ota(path: &Path) -> Result<(String, u64, HashMap<String, String>)> {
    let mut archive = ZipReader::open(File::open(path)?).map_err(|e| {
        WorkerError::msg(format!(
            "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
        ))
    })?;
    let payload_info = archive.get("payload.bin").cloned().map_err(|e| {
        WorkerError::msg(format!(
            "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
        ))
    })?;
    if payload_info.uncompressed_size < 24 {
        return Err(WorkerError::msg("The OTA payload is empty or truncated."));
    }
    {
        archive.seek_entry_data("payload.bin").map_err(|e| {
            WorkerError::msg(format!(
                "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
            ))
        })?;
        let mut magic = [0u8; 4];
        archive
            .reader_mut()
            .read_exact(&mut magic)
            .map_err(|e| {
                WorkerError::msg(format!(
                    "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
                ))
            })?;
        if &magic != b"CrAU" {
            return Err(WorkerError::msg(
                "payload.bin has an invalid Android payload header.",
            ));
        }
    }
    let meta_bytes = archive
        .read_entry_bytes("META-INF/com/android/metadata", 4 * 1024 * 1024)
        .map_err(|e| {
            WorkerError::msg(format!(
                "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
            ))
        })?;
    let meta_str = String::from_utf8(meta_bytes).map_err(|e| {
        WorkerError::msg(format!(
            "Choose a full Android OTA ZIP containing payload.bin and metadata: {e}"
        ))
    })?;

    let fields: HashMap<String, String> = meta_str
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();

    if fields.get("ota-type").map(String::as_str).unwrap_or("AB") != "AB" {
        return Err(WorkerError::msg(
            "This appears to be an incremental OTA. A FULL OTA is required.",
        ));
    }

    if fields.get("pre-build").is_some_and(|v| !v.is_empty())
        || fields
            .get("pre-build-incremental")
            .is_some_and(|v| !v.is_empty())
    {
        if payload_info.compression_method != 0 {
            return Err(WorkerError::msg(
                "This appears to be an incremental OTA. A FULL OTA is required: compressed payload.bin",
            ));
        }
        archive.seek_entry_data("payload.bin").map_err(|e| {
            WorkerError::msg(format!(
                "This appears to be an incremental OTA. A FULL OTA is required: {e}"
            ))
        })?;
        let mut limited = archive.reader_mut().take(payload_info.uncompressed_size);
        verify_full_payload(&mut limited, payload_info.uncompressed_size).map_err(|e| {
            WorkerError::msg(format!(
                "This appears to be an incremental OTA. A FULL OTA is required: {e}"
            ))
        })?;
    }

    let raw_ver = fields
        .get("version_name")
        .filter(|s| !s.is_empty())
        .or_else(|| fields.get("ota_version").filter(|s| !s.is_empty()))
        .or_else(|| fields.get("post-build-incremental"))
        .map(String::as_str)
        .unwrap_or("");

    let ver_re = Regex::new(r"\d+(?:\.\d+){1,4}").unwrap();
    let matches: Vec<&str> = ver_re.find_iter(raw_ver).map(|m| m.as_str()).collect();
    let version = if !matches.is_empty() {
        matches
            .iter()
            .rev()
            .max_by_key(|m| m.len())
            .unwrap()
            .to_string()
    } else {
        let non_word = Regex::new(r"[^\w.()+-]").unwrap();
        let cleaned = non_word.replace_all(raw_ver, "_");
        cleaned.chars().take(80).collect()
    };

    if version.is_empty() {
        return Err(WorkerError::msg(
            "No version_name, ota_version or post-build-incremental found in OTA metadata.",
        ));
    }

    Ok((version, payload_info.uncompressed_size, fields))
}

pub fn check_environment(root: &Path, logger: &Logger) -> Result<()> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let os_ok = matches!(
        (os, arch),
        ("linux" | "windows", "x86_64" | "amd64") | ("macos", "aarch64" | "arm64")
    );
    if !os_ok {
        return Err(WorkerError::msg(
            "This package requires x86-64 Linux/Windows or Apple Silicon (arm64) macOS.",
        ));
    }
    if executable("aria2c", root).is_none() && executable("curl", root).is_none() {
        return Err(WorkerError::msg(
            "Download tools missing. Keep bundled aria2c beside the app or install curl.",
        ));
    }
    for rel in [
        tool_path(root, "otaripper"),
        tool_path(root, "lpmake"),
        root.join("build_tools_assets/avbtool.py"),
    ] {
        if !rel.is_file() {
            return Err(WorkerError::msg(format!(
                "Missing project asset: {}. Keep the full project beside the launcher.",
                rel.display()
            )));
        }
    }
    let os_label = if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    let arch_label = if cfg!(windows) { "AMD64" } else { arch };
    logger.println(&format!(
        "Backend: {os_label} {arch_label} • Rust native worker"
    ));
    logger.println("Required tools and bundled binaries found.");
    logger.println("Downloads: aria2c (8 connections), with curl fallback.");
    let free = disk_free_bytes(root)?;
    logger.println(&format!(
        "Free space in project: {:.1} GiB",
        free as f64 / GIB as f64
    ));
    Ok(())
}

pub fn normalize_assets(
    repo: &Path,
    target: &Path,
    dev: &str,
    cancel: &CancelToken,
) -> Result<()> {
    for directory in [
        "build_scripts",
        "scripts",
        "otaripper",
        "lpmake",
        "build_tools_assets",
        "Platform-Tools",
    ] {
        copy_tree(&repo.join(directory), &target.join(directory), cancel)?;
    }
    let manifest_exists = repo.join("bloat/assets-manifest.json").is_file();
    for directory in ["bloat", "flasher_scripts"] {
        if directory == "bloat" && manifest_exists {
            continue;
        }
        let src = repo.join(directory).join(dev);
        if src.exists() {
            copy_tree(&src, &target.join(directory).join(dev), cancel)?;
        }
    }
    let manifest = repo.join("bloat/assets-manifest.json");
    if manifest.is_file() {
        fs::create_dir_all(target.join("bloat"))?;
        fs::copy(&manifest, target.join("bloat/assets-manifest.json"))?;
    }

    let mut stack = vec![target.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in fs::read_dir(&cur)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                let is_sh = p.extension().and_then(|s| s.to_str()) == Some("sh");
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let is_bin = matches!(
                    fname,
                    "otaripper"
                        | "lpmake"
                        | "update-binary"
                        | "pack_super"
                        | "unpack_super"
                        | "pack_super_regional"
                        | "volprompt"
                );
                if is_sh {
                    let norm = replace_crlf(&fs::read(&p)?);
                    fs::write(&p, norm)?;
                }
                #[cfg(unix)]
                if is_sh || is_bin {
                    use std::os::unix::fs::PermissionsExt;
                    let mut perms = fs::metadata(&p)?.permissions();
                    perms.set_mode(perms.mode() | 0o111);
                    let _ = fs::set_permissions(&p, perms);
                }
                #[cfg(not(unix))]
                let _ = is_bin;
            }
        }
    }
    Ok(())
}

pub fn package(result: &Path, dest: &Path, cancel: &CancelToken, logger: &Logger) -> Result<()> {
    logger.println("Compressing final ZIP…");
    let cfg = fastzip::Config {
        source_dir: result.to_path_buf(),
        dest_zip: dest.to_path_buf(),
        level: 3,
        threads: 0,
        cancel_file: cancel.marker_path().map(Path::to_path_buf),
        write_sha256: true,
    };
    fastzip::run(&cfg)?;
    Ok(())
}

fn resolve_bloat_source(args: &WorkerArgs, repo: &Path) -> PathBuf {
    let raw = if !args.bloat_dir.is_empty() {
        args.bloat_dir.clone()
    } else if let Ok(env_dir) = std::env::var("BLOAT_SOURCE_DIR")
        && !env_dir.is_empty()
    {
        env_dir
    } else {
        repo.join("bloat").display().to_string()
    };
    let expanded = expand_tilde(&raw);
    canonicalize_clean(&expanded)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from);
        if let Some(h) = home {
            if raw == "~" {
                return h;
            }
            return h.join(&raw[2..]);
        }
    }
    PathBuf::from(raw)
}

fn require_local_bloat(
    args: &WorkerArgs,
    repo: &Path,
    dev: &str,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<()> {
    let manifest_path = repo.join("bloat/assets-manifest.json");
    if manifest_path.is_file() {
        let source = resolve_bloat_source(args, repo);
        let manifest = load_manifest(&manifest_path)?;
        let (downloaded, total) =
            inspect_downloads(&manifest, &source, dev, &args.kind, &args.region, cancel)?;
        if total > 0 && downloaded != total {
            return Err(WorkerError::msg(format!(
                "Local bloat files required: {downloaded}/{total} verified. Complete step 2 before building."
            )));
        }
        logger.println(&format!("Local bloat files verified: {total}"));
    }
    Ok(())
}

fn selected_release(args: &WorkerArgs, role: &str) -> Result<Option<CatalogEntry>> {
    let release_id = if role == "ota" {
        &args.ota_catalog_id
    } else {
        &args.base_catalog_id
    };
    if release_id.is_empty() {
        return Ok(None);
    }
    let tgt_map = targets(&args.device, &args.kind, &args.region)
        .map_err(|e| WorkerError::msg(e.to_string()))?;
    let Some((dev_name, region_code)) = tgt_map.get(role) else {
        return Err(WorkerError::msg("A BASE OTA is not used for this selection."));
    };
    let cache_dir = args.repo.join(".ota-catalog");
    find_release(&cache_dir, release_id, dev_name, region_code).map(Some)
}

fn fetch_source(
    project_root: &Path,
    raw_source: &str,
    dest: &Path,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<(String, u64, HashMap<String, String>)> {
    let cleaned = clean_source(raw_source);
    if cleaned.is_empty() {
        return Err(WorkerError::msg(
            "Select a full OTA file or enter its HTTPS download URL.",
        ));
    }
    if is_url(&cleaned) {
        let host = Url::parse(&cleaned)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        logger.println(&format!("Downloading {} from {host}", dest.file_name().unwrap().to_string_lossy()));
        let part = PathBuf::from(format!("{}.part", dest.display()));
        let headers = vec![
            String::from("User-Agent: Dalvik/2.1.0 (Linux; U; Android 16; CPH2653 Build/AP3A.240617.008)"),
            String::from("userId: oplus-ota|15002017"),
            String::from("language: en-US"),
            String::from("brand: oneplus-exp"),
        ];
        let verifier = |p: &Path| validate_ota(p).is_ok();
        download_url(
            &cleaned,
            &part,
            DownloadOptions {
                root: project_root,
                headers: &headers,
                cancel,
                logger,
                checksum: None,
                expected_bytes: None,
                resolve: None,
                verify: Some(&verifier),
            },
        )?;
        replace_file(&part, dest)?;
    } else {
        let expanded = expand_tilde(&cleaned);
        let path = canonicalize_clean(&expanded);
        if !path.is_file() {
            return Err(WorkerError::msg(format!(
                "OTA file not found: {}",
                path.display()
            )));
        }
        validate_ota(&path)?;
        logger.println(&format!(
            "Copying {} into the job folder…",
            path.file_name().unwrap().to_string_lossy()
        ));
        copy_chunked(&path, dest, cancel)?;
    }
    validate_ota(dest)
}

pub fn fetch_ota_for_test(
    project_root: &Path,
    url: &str,
    dest: &Path,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<()> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    download_url(
        url,
        &part,
        DownloadOptions {
            root: project_root,
            headers: &[],
            cancel,
            logger,
            checksum: None,
            expected_bytes: None,
            resolve: None,
            verify: None,
        },
    )?;
    replace_file(&part, dest)?;
    Ok(())
}

fn verify_md5_and_sha256(
    path: &Path,
    expected_md5: Option<&str>,
    expected_sha256: Option<&str>,
    cancel: &CancelToken,
) -> Result<()> {
    let mut file = File::open(path)?;
    let mut md5_h = expected_md5.map(|_| Md5::new());
    let mut sha_h = expected_sha256.map(|_| Sha256::new());
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        cancel.check()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(h) = md5_h.as_mut() {
            h.update(&buf[..n]);
        }
        if let Some(h) = sha_h.as_mut() {
            h.update(&buf[..n]);
        }
    }
    if let (Some(h), Some(exp)) = (md5_h, expected_md5) {
        let got = hex_lower(&h.finalize());
        if !got.eq_ignore_ascii_case(exp) {
            return Err(WorkerError::msg(
                "Downloaded OTA checksum does not match the catalog. Retry the download.",
            ));
        }
    }
    if let (Some(h), Some(exp)) = (sha_h, expected_sha256) {
        let got = hex_lower(&h.finalize());
        if !got.eq_ignore_ascii_case(exp) {
            return Err(WorkerError::msg(
                "Downloaded OTA checksum does not match the catalog. Retry the download.",
            ));
        }
    }
    Ok(())
}

fn prepare_ota(
    project_root: &Path,
    args: &WorkerArgs,
    role: &str,
    destination: &Path,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<(String, u64, HashMap<String, String>)> {
    let has_cat_id = if role == "ota" {
        !args.ota_catalog_id.is_empty()
    } else {
        !args.base_catalog_id.is_empty()
    };
    let entry = if has_cat_id {
        let args_c = args.clone();
        let role_c = role.to_string();
        checked_call(cancel, move || selected_release(&args_c, &role_c))?
    } else {
        None
    };

    let mut source = if role == "ota" {
        args.ota.clone()
    } else {
        args.base.clone()
    };

    if let Some(ref ent) = entry {
        logger.println(&format!(
            "Catalog OTA: {} / {} / {}",
            ent.device, ent.region, ent.version
        ));
        if let Some(size) = ent.size
            && size > 0
            && disk_free_bytes(destination.parent().unwrap_or(destination))? < size + GIB
        {
            return Err(WorkerError::msg(
                "Not enough space to download this OTA. Choose another output drive.",
            ));
        }
        cancel.check()?;
        let ent_clone = ent.clone();
        source = checked_call(cancel, move || resolve_link(&ent_clone))?;
        cancel.check()?;
    }

    if args.download_ota {
        logger.println("STEP 2/5 • Download full OTA");
    }
    let result = fetch_source(project_root, &source, destination, cancel, logger)?;
    if args.download_ota {
        logger.println("STEP 3/5 • Verify full OTA ZIP");
    }

    if let Some(ref ent) = entry {
        if let Some(size) = ent.size
            && size > 0
            && fs::metadata(destination)?.len() != size
        {
            return Err(WorkerError::msg(
                "Downloaded OTA size does not match the catalog. Retry the download.",
            ));
        }
        let md5_opt = ent.md5.as_deref().filter(|s| !s.is_empty());
        let sha_opt = ent.sha256.as_deref().filter(|s| !s.is_empty());
        if md5_opt.is_some() || sha_opt.is_some() {
            let md5_re = Regex::new(r"^[0-9a-fA-F]{32}$").unwrap();
            let sha_re = Regex::new(r"^[0-9a-fA-F]{64}$").unwrap();
            if md5_opt.is_some_and(|v| !md5_re.is_match(v))
                || sha_opt.is_some_and(|v| !sha_re.is_match(v))
            {
                return Err(WorkerError::msg("The catalog has an invalid OTA checksum."));
            }
            let mut names = Vec::new();
            if md5_opt.is_some() {
                names.push("MD5");
            }
            if sha_opt.is_some() {
                names.push("SHA256");
            }
            logger.println(&format!(
                "Verifying catalog {} checksums…",
                names.join(" and ")
            ));
            if args.download_ota {
                logger.println("STEP 4/5 • Verify catalog checksum");
            }
            verify_md5_and_sha256(destination, md5_opt, sha_opt, cancel)?;
        }
    }

    Ok(result)
}

fn plan_matched_odm(
    args: &WorkerArgs,
    cancel: &CancelToken,
) -> Result<(CatalogData, Option<CatalogEntry>)> {
    let cache_dir = args.repo.join(".ota-catalog");
    let data = checked_call(cancel, move || load_catalog(&cache_dir, false, false))?;
    let target = if !args.ota_catalog_id.is_empty() {
        let args_c = args.clone();
        checked_call(cancel, move || selected_release(&args_c, "ota"))?
    } else {
        None
    };
    if let Some(ref t) = target {
        matching_odm(&data, t)?;
    }
    Ok((data, target))
}

fn prepare_matched_odm(
    args: &WorkerArgs,
    metadata: &HashMap<String, String>,
    download: &Path,
    plan: (CatalogData, Option<CatalogEntry>),
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<(PathBuf, Value)> {
    let (data, maybe_target) = plan;
    let actual_target = release_from_metadata(&data, "OP 15R", &args.region, metadata)?;
    let target = match maybe_target {
        None => actual_target,
        Some(t) => {
            if actual_target.id != t.id {
                return Err(WorkerError::msg(
                    "The target download returned a different OTA version. ODM matching stopped.",
                ));
            }
            t
        }
    };
    let patch = patch_date(metadata.get("post-security-patch-level").map(String::as_str))?;
    let target_patch = patch_date(target.security_patch.as_deref())?;
    if patch != target_patch {
        return Err(WorkerError::msg(
            "The target OTA security patch differs from its catalog entry. The ODM source cannot be matched safely.",
        ));
    }

    let donor = matching_odm(&data, &target)?;
    logger.println(&format!(
        "Matched ODM source: {} / {} / {} / security patch {patch}",
        donor.device, donor.region, donor.version
    ));
    let donor_c = donor.clone();
    let url = checked_call(cancel, move || resolve_link(&donor_c))?;
    logger.println("Verifying donor OTA metadata using HTTP ranges…");

    let url_c = url.clone();
    let cancel_c = cancel.clone();
    let donor_metadata = checked_call(cancel, move || ota_metadata(&url_c, &cancel_c)).map_err(|e| {
        if e.is_cancelled() {
            e
        } else {
            WorkerError::msg(format!(
                "Could not verify the ODM source OTA using HTTP ranges. No full-OTA fallback is used. ({e})"
            ))
        }
    })?;

    let donor_patch = patch_date(
        donor_metadata
            .get("post-security-patch-level")
            .map(String::as_str),
    )?;
    if donor_patch != patch {
        return Err(WorkerError::msg(
            "The donor OTA security patch differs from the target. ODM download stopped.",
        ));
    }
    let actual_donor = release_from_metadata(&data, "OP ACE 6T", "CN", &donor_metadata)?;
    if actual_donor.id != donor.id {
        return Err(WorkerError::msg(
            "The donor link returned a different OTA version. ODM download stopped.",
        ));
    }

    logger.println(
        "Downloading ONLY odm.img from the matched OTA; the full Ace 6T OTA is not downloaded.",
    );
    let directory = extract(
        &args.repo,
        &url,
        &download.join("matched-odm"),
        Some(&["odm"]),
        true,
        cancel,
        logger,
    )?;
    let odm = directory.join("odm.img");
    let mut img_names = Vec::new();
    for entry in fs::read_dir(&directory)? {
        let p = entry?.path();
        if p.extension().and_then(|s| s.to_str()) == Some("img") {
            img_names.push(p.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    if !odm.is_file() || fs::metadata(&odm)?.len() == 0 || img_names != ["odm.img"] {
        return Err(WorkerError::msg(
            "Selective extraction did not produce exactly one non-empty odm.img.",
        ));
    }
    let digest = sha256_file(&odm, cancel)?;
    let odm_bytes = fs::metadata(&odm)?.len();
    let receipt = json!({
        "catalog_id": donor.id,
        "device": donor.device,
        "region": donor.region,
        "version": donor.version,
        "security_patch": patch,
        "sha256": digest,
        "bytes": odm_bytes,
    });
    Ok((odm, receipt))
}

fn pack_vulnerable_abl(
    _repo: &Path,
    image_directory: &Path,
    region: &str,
    bloat_directory: &Path,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<Value> {
    let folder = bloat_folder("X9U", "Super Flasher", region);
    let source = bloat_directory
        .join("X9U")
        .join(folder)
        .join("abl-16.0.6.img");
    if !source.is_file() || sha256_file(&source, cancel)? != X9U_ABL_SHA256 {
        return Err(WorkerError::msg(
            "The X9U ABL 16.0.6 bloat image is missing or has an incorrect checksum. Complete Download bloat in step 2.",
        ));
    }
    cancel.check()?;
    copy_chunked(&source, &image_directory.join("abl.img"), cancel)?;
    logger.println("Packed X9U vulnerable ABL 16.0.6 as abl.img.");
    Ok(json!({
        "version": "16.0.6",
        "sha256": X9U_ABL_SHA256,
        "bytes": fs::metadata(&source)?.len(),
    }))
}

pub fn build(project_root: &Path, args: &WorkerArgs, logger: &Logger) -> Result<PathBuf> {
    let repo_expanded = expand_tilde(&args.repo.display().to_string());
    let repo = canonicalize_clean(&repo_expanded);
    check_environment(&repo, logger)?;
    let catalog = Catalog::load(&repo)?;
    let (dev, builder, _template) = catalog.selection(&args.device, &args.kind, &args.region)?;

    if dev == "X9U" && args.vulnerable_abl.is_none() {
        return Err(WorkerError::msg(
            "Choose Yes (--vulnerable-abl) or No (--stock-abl) for X9U ABL before building.",
        ));
    }
    if args.vulnerable_abl == Some(true) && dev != "X9U" {
        return Err(WorkerError::msg(
            "The vulnerable ABL option is available only for X9U builds.",
        ));
    }

    let cancel = CancelToken::new(args.cancel.clone());
    require_local_bloat(args, &repo, &dev, &cancel, logger)?;

    let output_expanded = expand_tilde(&args.output.display().to_string());
    fs::create_dir_all(&output_expanded)?;
    let output = canonicalize_clean(&output_expanded);
    if !args.fixture && disk_free_bytes(&output)? < GIB {
        return Err(WorkerError::msg(
            "Less than 1 GiB available in the output folder.",
        ));
    }

    let needs_base = builder == "BUILD_ACE6_OOS.sh";
    if needs_base && args.base.is_empty() && args.base_catalog_id.is_empty() {
        return Err(WorkerError::msg(
            "Ace 6 OxygenOS needs the Ace 6 ColorOS BASE full OTA and the 15R India TARGET full OTA.",
        ));
    }

    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let hex6 = format!(
        "{:06x}",
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
            ^ std::process::id())
            & 0xff_ffff
    );
    let job = output.join(format!("{stamp}-{hex6}"));
    fs::create_dir_all(&job)?;
    logger.println(&format!("Job folder: {}", job.display()));

    let _ = logger.attach_log(&job.join("build.log"));
    let run_res = (|| -> Result<PathBuf> {
        let download = job.join("download");
        fs::create_dir_all(&download)?;
        logger.println("STEP 1/5 • Prepare OTA");

        let odm_plan = if needs_matched_odm(&args.device, &args.kind, &args.region) {
            Some(plan_matched_odm(args, &cancel)?)
        } else {
            None
        };

        let (version, mut payload_size, metadata) = prepare_ota(
            project_root,
            args,
            "ota",
            &download.join("OTA.zip"),
            &cancel,
            logger,
        )?;
        if needs_base {
            let (_, base_size, _) = prepare_ota(
                project_root,
                args,
                "base",
                &download.join("BASE.zip"),
                &cancel,
                logger,
            )?;
            payload_size += base_size;
        }
        let pre_device = metadata
            .get("pre-device")
            .map(String::as_str)
            .unwrap_or("not specified");
        logger.println(&format!("OTA version: {version}; target devices: {pre_device}"));

        let mult = (if needs_base { 5u64 } else { 4u64 }) - u64::from(args.no_zip);
        let required = (2 * GIB).max(payload_size.saturating_mul(mult));
        let free = disk_free_bytes(&job)?;
        if !args.fixture && free < required {
            return Err(WorkerError::msg(format!(
                "Not enough disk space: {:.1} GiB free; allow at least {:.1} GiB for this payload. Choose another output drive.",
                free as f64 / GIB as f64,
                required as f64 / GIB as f64
            )));
        }

        let (odm_path, odm_receipt) = if let Some(plan) = odm_plan {
            let (p, rec) = prepare_matched_odm(args, &metadata, &download, plan, &cancel, logger)?;
            (Some(p), Some(rec))
        } else {
            (None, None)
        };

        logger.println("STEP 2/5 • Stage flasher and device assets");
        let assets = job.join("assets");
        normalize_assets(&repo, &assets, &dev, &cancel)?;
        let source = resolve_bloat_source(args, &repo);
        let staged = stage(
            project_root,
            &assets,
            &job.join("stage"),
            &dev,
            &args.kind,
            &args.region,
            &source,
            &cancel,
            logger,
        )?;

        logger.println("STEP 3/5 • Extract partitions and build flasher");
        let result = build_images(
            &assets,
            &staged,
            &download,
            &dev,
            &args.kind,
            &args.region,
            catalog.super_size(&dev, &args.region),
            &builder,
            odm_path.as_deref(),
            &cancel,
            logger,
        )?;
        if !result.is_dir() {
            return Err(WorkerError::msg(format!(
                "Builder did not create the expected output: {}",
                result.display()
            )));
        }

        let boot_dir = result.join(image_folder(&dev, &args.region));
        let abl_receipt = if args.vulnerable_abl == Some(true) {
            Some(pack_vulnerable_abl(
                &repo,
                &boot_dir,
                &args.region,
                &source,
                &cancel,
                logger,
            )?)
        } else {
            None
        };

        if !boot_dir.join("boot.img").is_file() {
            return Err(WorkerError::msg(
                "Build output has no boot.img. The OTA may be incomplete or incompatible.",
            ));
        }
        if args.kind.contains("Super") && !result.join("super.img").is_file() {
            return Err(WorkerError::msg("Build output has no super.img."));
        }

        let suffix = if args.region == "CN" {
            "COS"
        } else {
            args.region.as_str()
        };
        let prefix = if args.fixture {
            "TEST-DO-NOT-FLASH "
        } else {
            ""
        };
        let mut filename = format!("{prefix}{} {dev} {suffix} {version}", args.kind);
        if !args.no_zip {
            filename.push_str(".zip");
        }
        let dest = job.join(&filename);
        if args.no_zip {
            logger.println("STEP 4/5 • Finalize flasher folder");
            cancel.check()?;
            replace_file(&result, &dest)?;
        } else {
            logger.println("STEP 4/5 • Package ZIP and calculate SHA-256");
            package(&result, &dest, &cancel, logger)?;
        }
        cancel.check()?;

        let mut manifest = json!({
            "device": args.device,
            "flasher_type": args.kind,
            "region": args.region,
            "version": version,
            "artifact": filename,
            "created": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
            "test_fixture": args.fixture,
            "output_format": if args.no_zip { "folder" } else { "zip" },
        });
        if let Some(odm_r) = odm_receipt {
            manifest["odm_source"] = odm_r;
        }
        if let Some(abl_r) = abl_receipt {
            manifest["abl_source"] = abl_r;
        }
        fs::write(
            job.join("build.json"),
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;

        logger.println("Removing temporary working files…");
        for dir in [&assets, &job.join("stage"), &download] {
            remove_dir_all_if_exists(dir)?;
        }
        cancel.check()?;

        logger.println("STEP 5/5 • Complete");
        let label = if args.no_zip { "Folder" } else { "ZIP" };
        let key = if args.no_zip { "folder" } else { "zip" };
        let format_str = if args.no_zip { "folder" } else { "zip" };
        logger.println(&format!("{label}: {}", dest.display()));
        let res_json = json!({
            "job": job.display().to_string(),
            key: dest.display().to_string(),
            "format": format_str,
        });
        logger.println(&format!("@@RESULT {res_json}"));
        Ok(dest)
    })();

    if let Err(ref e) = run_res {
        logger.println(&format!("ERROR: {e}"));
    }
    logger.detach_log();

    if let Err(ref e) = run_res
        && e.is_cancelled()
    {
        logger.println("Removing cancelled build output…");
        let _ = remove_dir_all_if_exists(&job);
        logger.println("Cancelled build output removed.");
    }

    run_res
}

pub fn download_ota(project_root: &Path, args: &WorkerArgs, logger: &Logger) -> Result<()> {
    let repo_expanded = expand_tilde(&args.repo.display().to_string());
    let repo = canonicalize_clean(&repo_expanded);
    Catalog::load(&repo)?.selection(&args.device, &args.kind, &args.region)?;
    let role = args.download_role.as_str();
    let cat_id = if role == "ota" {
        &args.ota_catalog_id
    } else {
        &args.base_catalog_id
    };
    if cat_id.is_empty() {
        return Err(WorkerError::msg("Select an OTA catalog version first."));
    }
    let dest_expanded = expand_tilde(&args.download_path);
    let destination = if dest_expanded.is_absolute() {
        dest_expanded
    } else {
        std::env::current_dir()?.join(dest_expanded)
    };
    if destination.exists() {
        return Err(WorkerError::msg(
            "The destination already exists. Choose a new filename or use the existing local OTA.",
        ));
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let cancel = CancelToken::new(args.cancel.clone());
    let tmp_dir = parent.join(format!(
        ".ota-download-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&tmp_dir)?;
    let downloaded = tmp_dir.join("OTA.zip");

    let res = (|| -> Result<String> {
        logger.println("STEP 1/5 • Resolve selected OTA");
        let (version, _, _) =
            prepare_ota(project_root, args, role, &downloaded, &cancel, logger)?;
        cancel.check()?;
        replace_file(&downloaded, &destination)?;
        Ok(version)
    })();

    let _ = remove_dir_all_if_exists(&tmp_dir);
    let version = res?;
    logger.println(&format!("STEP 5/5 • OTA {version} downloaded and verified"));
    let payload = json!({
        "role": role,
        "file": destination.display().to_string(),
    });
    logger.println(&format!("@@OTA_RESULT {payload}"));
    Ok(())
}

pub fn download_bloat(project_root: &Path, args: &WorkerArgs, logger: &Logger) -> Result<()> {
    let repo_expanded = expand_tilde(&args.repo.display().to_string());
    let repo = canonicalize_clean(&repo_expanded);
    let (dev, _, _) = Catalog::load(&repo)?.selection(&args.device, &args.kind, &args.region)?;
    let dest_expanded = expand_tilde(&args.bloat_dir);
    fs::create_dir_all(&dest_expanded)?;
    let destination = canonicalize_clean(&dest_expanded);
    let cache = if let Ok(env_c) = std::env::var("BLOAT_CACHE_DIR")
        && !env_c.is_empty()
    {
        let p = expand_tilde(&env_c);
        fs::create_dir_all(&p)?;
        canonicalize_clean(&p)
    } else {
        destination.join(".cache")
    };

    logger.println("STEP 1/5 • Check selected bloat files");
    logger.println(&format!("Bloat folder: {}", destination.display()));
    logger.println("STEP 2/5 • Download and verify bloat");

    let cancel = CancelToken::new(args.cancel.clone());
    let manifest = load_manifest(&repo.join("bloat/assets-manifest.json"))?;
    match materialize(
        project_root,
        &repo,
        &cache,
        &manifest,
        &dev,
        &args.kind,
        &args.region,
        Some(&destination),
        None,
        false,
        false,
        &cancel,
        logger,
    ) {
        Ok(_) => {
            logger.println("STEP 5/5 • Bloat files ready");
            let payload = json!({ "folder": destination.display().to_string() });
            logger.println(&format!("@@BLOAT_RESULT {payload}"));
            Ok(())
        }
        Err(e) if e.is_cancelled() => Err(WorkerError::cancelled(
            "Bloat download cancelled. Completed images have been kept in the chosen folder.",
        )),
        Err(e) => Err(e),
    }
}
