use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{
    CancelToken, Logger, Result, WorkerError, canonicalize_clean, disk_free_bytes, hex_lower,
    replace_file, sha256_file,
};
use crate::http::{DownloadOptions, download_url, release_url, resolve_release_url};

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AssetPart {
    pub asset_id: u64,
    pub asset_name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AssetSpec {
    #[serde(default)]
    pub asset_id: u64,
    #[serde(default)]
    pub asset_name: String,
    pub encoding: String,
    pub bytes: u64,
    pub raw_bytes: u64,
    pub sha256: String,
    pub raw_sha256: String,
    #[serde(default)]
    pub parts: Option<Vec<AssetPart>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BloatManifest {
    pub schema_version: u64,
    pub repository: String,
    #[serde(default)]
    pub tag: String,
    pub assets: HashMap<String, AssetSpec>,
    pub files: HashMap<String, String>,
}

pub fn load_manifest(path: &Path) -> Result<BloatManifest> {
    let text = fs::read_to_string(path)?;
    let data: BloatManifest = serde_json::from_str(&text)
        .map_err(|e| WorkerError::msg(format!("Invalid bloat manifest: {e}")))?;
    if data.schema_version != 1 {
        return Err(WorkerError::msg("Unsupported bloat manifest version"));
    }
    let repo_re = Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").unwrap();
    if !repo_re.is_match(&data.repository) {
        return Err(WorkerError::msg("Invalid release repository in bloat manifest"));
    }
    let hex64 = Regex::new(r"^[a-f0-9]{64}$").unwrap();
    let name_re = Regex::new(r"^[A-Za-z0-9_.-]+$").unwrap();

    for (key, asset) in &data.assets {
        if !hex64.is_match(key) || key != &asset.raw_sha256 {
            return Err(WorkerError::msg("Invalid raw asset checksum in manifest"));
        }
        if !hex64.is_match(&asset.sha256) {
            return Err(WorkerError::msg("Invalid transport checksum in manifest"));
        }
        if !matches!(asset.encoding.as_str(), "identity" | "gzip") {
            return Err(WorkerError::msg("Unsupported bloat asset encoding"));
        }
        if asset.bytes == 0 || asset.raw_bytes == 0 {
            return Err(WorkerError::msg("Invalid asset size or ID in manifest"));
        }

        let parts_slice: Vec<AssetPart> = if let Some(parts) = &asset.parts {
            if !(2..=100).contains(&parts.len()) {
                return Err(WorkerError::msg("Invalid multipart asset"));
            }
            parts.clone()
        } else {
            vec![AssetPart {
                asset_id: asset.asset_id,
                asset_name: asset.asset_name.clone(),
                bytes: asset.bytes,
                sha256: asset.sha256.clone(),
            }]
        };
        let mut sum = 0u64;
        for part in &parts_slice {
            if part.asset_id == 0 {
                return Err(WorkerError::msg("Invalid release asset ID"));
            }
            if part.bytes == 0 || part.bytes >= 2 * GIB {
                return Err(WorkerError::msg("Invalid release asset size"));
            }
            if !hex64.is_match(&part.sha256) {
                return Err(WorkerError::msg("Invalid release asset checksum"));
            }
            if !name_re.is_match(&part.asset_name) {
                return Err(WorkerError::msg("Invalid release asset name"));
            }
            sum = sum.saturating_add(part.bytes);
        }
        if sum != asset.bytes {
            return Err(WorkerError::msg("Multipart asset size mismatch"));
        }
    }

    for (filename, key) in &data.files {
        let parts: Vec<&str> = filename.split('/').collect();
        if parts.len() < 4
            || parts[0] != "bloat"
            || parts.contains(&"..")
            || parts.contains(&".")
            || parts.iter().any(|p| p.is_empty())
            || filename.contains('\\')
            || !filename.ends_with(".img")
        {
            return Err(WorkerError::msg(format!(
                "Unsafe bloat destination in manifest: {filename}"
            )));
        }
        if !data.assets.contains_key(key) {
            return Err(WorkerError::msg("Bloat path references a missing asset"));
        }
    }

    Ok(data)
}

pub fn bloat_folder(device: &str, kind: &str, region: &str) -> String {
    if device == "X9U" && region == "CN" {
        return String::from("EU_BLOAT");
    }
    if device == "Ace6" && kind == "SuperHybrid Flasher" && region == "IN" {
        return String::from("OOS_BLOAT");
    }
    format!("{region}_BLOAT")
}

pub fn selected_paths(
    manifest: &BloatManifest,
    device: &str,
    kind: &str,
    region: &str,
    static_odm: bool,
) -> Result<Vec<String>> {
    let dev_re = Regex::new(r"^[A-Za-z0-9]+$").unwrap();
    let reg_re = Regex::new(r"^[A-Z]{2,3}$").unwrap();
    if !dev_re.is_match(device) {
        return Err(WorkerError::msg("Invalid device ID"));
    }
    if !reg_re.is_match(region) {
        return Err(WorkerError::msg("Invalid region code"));
    }
    let main = bloat_folder(device, kind, region);
    let prefix = format!("bloat/{device}/");
    let mut extra: HashSet<String> = HashSet::new();
    if region == "CN" && device != "X9U" {
        extra.insert(format!("{prefix}GLO_BLOAT/my_preload.img"));
    }
    if device == "13" && kind == "SuperHybrid Flasher" && region != "CN" {
        for name in ["my_region", "oplusstanvbk"] {
            extra.insert(format!("{prefix}COS_FILES_HERE/{name}.img"));
        }
    }
    if device == "13T" && kind == "Super Flasher" && region == "IN" {
        for name in ["my_region", "oplusstanvbk", "odm"] {
            extra.insert(format!("{prefix}FIXES/{name}.img"));
        }
    }
    if device == "GT7Pro" && kind == "Super Flasher" && region == "EU" {
        for name in ["my_region", "oplusstanvbk"] {
            extra.insert(format!("{prefix}FIXES/{name}.img"));
        }
    }

    let main_prefix = format!("{prefix}{main}/");
    let mut keys: Vec<String> = manifest
        .files
        .keys()
        .filter(|path| {
            let selected = path.starts_with(&main_prefix) || extra.contains(*path);
            let skip_odm = !static_odm
                && device == "Ace6T"
                && kind == "Super Flasher"
                && matches!(region, "IN" | "GLO")
                && path.ends_with("/odm.img");
            selected && !skip_odm
        })
        .cloned()
        .collect();
    keys.sort();
    Ok(keys)
}

fn matches_file(path: &Path, size: u64, checksum: &str, cancel: &CancelToken) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    if fs::metadata(path)?.len() != size {
        return Ok(false);
    }
    Ok(sha256_file(path, cancel)? == checksum)
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn download_asset(
    project_root: &Path,
    repository: &str,
    asset: &AssetSpec,
    cache: &Path,
    tag: &str,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<PathBuf> {
    fs::create_dir_all(cache)?;
    let ext = if asset.encoding == "gzip" {
        ".img.gz"
    } else {
        ".img"
    };
    let path = cache.join(format!("{}{}", asset.sha256, ext));
    if matches_file(&path, asset.bytes, &asset.sha256, cancel)? {
        logger.println(&format!("  Using verified cached asset: {}", asset.asset_name));
        return Ok(path);
    }

    let largest_part = asset
        .parts
        .as_ref()
        .and_then(|p| p.iter().map(|x| x.bytes).max())
        .unwrap_or(0);
    let required = asset
        .bytes
        .saturating_add(asset.raw_bytes.max(largest_part))
        .saturating_add(512 * 1024 * 1024);
    if disk_free_bytes(cache)? < required {
        return Err(WorkerError::msg(
            "Not enough disk space for the bloat asset cache",
        ));
    }

    let nonce = format!("{}-{}", std::process::id(), unique_suffix());
    let partial = cache.join(format!("{}{}.part-{nonce}", asset.sha256, ext));
    let chunk_path = cache.join(format!("{}{}.part-{nonce}.chunk", asset.sha256, ext));
    logger.println(&format!("  Downloading release asset: {}", asset.asset_name));

    let res = (|| -> Result<PathBuf> {
        if let Some(parts) = &asset.parts {
            let mut combined = File::create(&partial)?;
            for (idx, part) in parts.iter().enumerate() {
                cancel.check()?;
                logger.println(&format!(
                    "  Part {}/{}: {}",
                    idx + 1,
                    parts.len(),
                    part.asset_name
                ));
                let url = release_url(repository, tag, &part.asset_name);
                let resolver = |addr: &str| {
                    resolve_release_url(addr, repository, part.asset_id, project_root, cancel)
                };
                download_url(
                    &url,
                    &chunk_path,
                    DownloadOptions {
                        root: project_root,
                        headers: &[],
                        cancel,
                        logger,
                        checksum: Some(&part.sha256),
                        expected_bytes: Some(part.bytes),
                        resolve: Some(&resolver),
                        verify: None,
                    },
                )?;
                let mut src = File::open(&chunk_path)?;
                let mut buf = vec![0u8; 4 * 1024 * 1024];
                loop {
                    cancel.check()?;
                    let n = io::Read::read(&mut src, &mut buf)?;
                    if n == 0 {
                        break;
                    }
                    combined.write_all(&buf[..n])?;
                }
                drop(src);
                let _ = fs::remove_file(&chunk_path);
            }
            combined.flush()?;
        } else {
            let url = release_url(repository, tag, &asset.asset_name);
            let resolver = |addr: &str| {
                resolve_release_url(addr, repository, asset.asset_id, project_root, cancel)
            };
            download_url(
                &url,
                &partial,
                DownloadOptions {
                    root: project_root,
                    headers: &[],
                    cancel,
                    logger,
                    checksum: Some(&asset.sha256),
                    expected_bytes: Some(asset.bytes),
                    resolve: Some(&resolver),
                    verify: None,
                },
            )?;
        }

        if !matches_file(&partial, asset.bytes, &asset.sha256, cancel)? {
            return Err(WorkerError::msg(format!(
                "Release asset size/SHA-256 mismatch: {}",
                asset.asset_name
            )));
        }
        replace_file(&partial, &path)?;
        Ok(path)
    })();

    let _ = fs::remove_file(&partial);
    let _ = fs::remove_file(&chunk_path);
    res
}

fn rel_from_bloat(relative: &str) -> Result<PathBuf> {
    let stripped = relative
        .strip_prefix("bloat/")
        .ok_or_else(|| WorkerError::msg(format!("Unsafe bloat destination: {relative}")))?;
    let mut pb = PathBuf::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(WorkerError::msg(format!(
                "Unsafe bloat destination: {relative}"
            )));
        }
        pb.push(Component::Normal(seg.as_ref()));
    }
    Ok(pb)
}

#[allow(clippy::too_many_arguments)]
pub fn materialize(
    project_root: &Path,
    root: &Path,
    cache: &Path,
    manifest: &BloatManifest,
    device: &str,
    kind: &str,
    region: &str,
    destination: Option<&Path>,
    source: Option<&Path>,
    local_only: bool,
    static_odm: bool,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<Vec<String>> {
    let paths = selected_paths(manifest, device, kind, region, static_odm)?;
    let tag = if manifest.tag.is_empty() {
        "bloat-assets-v1"
    } else {
        manifest.tag.as_str()
    };
    logger.println(&format!(
        "Bloat release: {} / {} • {} selected image path(s)",
        manifest.repository,
        tag,
        paths.len()
    ));

    let default_bloat = root.join("bloat");
    let chosen_bloat = destination.unwrap_or(&default_bloat);
    let _ = fs::create_dir_all(chosen_bloat);
    let bloat_root = canonicalize_clean(chosen_bloat);

    let mut objects: HashMap<String, PathBuf> = HashMap::new();
    for relative in &paths {
        cancel.check()?;
        let asset_key = &manifest.files[relative];
        let asset = &manifest.assets[asset_key];
        let rel_sub = rel_from_bloat(relative)?;
        let target = bloat_root.join(&rel_sub);
        if matches_file(&target, asset.raw_bytes, &asset.raw_sha256, cancel)? {
            logger.println(&format!("  Using verified local image: {relative}"));
            continue;
        }

        let mut local: Option<PathBuf> = None;
        if let Some(src_root) = source {
            let candidate = src_root.join(&rel_sub);
            if matches_file(&candidate, asset.raw_bytes, &asset.raw_sha256, cancel)? {
                logger.println(&format!("  Reusing downloaded image: {relative}"));
                local = Some(candidate);
            }
        }
        if local.is_none() && local_only {
            return Err(WorkerError::msg(format!(
                "Required bloat image is not available locally: {relative}. Complete step 2 before building."
            )));
        }

        let source_path = if let Some(loc) = &local {
            loc.clone()
        } else {
            if !objects.contains_key(&asset.sha256) {
                let downloaded = download_asset(
                    project_root,
                    &manifest.repository,
                    asset,
                    cache,
                    tag,
                    cancel,
                    logger,
                )?;
                objects.insert(asset.sha256.clone(), downloaded);
            }
            objects[&asset.sha256].clone()
        };

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let partial = target.with_file_name(format!(
            "{}.part-{}-{}",
            target.file_name().unwrap().to_string_lossy(),
            std::process::id(),
            unique_suffix()
        ));

        let copy_res = (|| -> Result<()> {
            let file = BufReader::with_capacity(1024 * 1024, File::open(&source_path)?);
            let mut reader: Box<dyn Read> = if local.is_none() && asset.encoding == "gzip" {
                Box::new(GzDecoder::new(file))
            } else {
                Box::new(file)
            };
            let mut dst = File::create(&partial)?;
            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut buf = vec![0u8; 4 * 1024 * 1024];
            loop {
                cancel.check()?;
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > asset.raw_bytes {
                    return Err(WorkerError::msg(
                        "Decompressed bloat image exceeds its declared size",
                    ));
                }
                hasher.update(&buf[..n]);
                dst.write_all(&buf[..n])?;
            }
            dst.flush()?;
            drop(dst);
            let digest = hex_lower(&hasher.finalize());
            if total != asset.raw_bytes || digest != asset.raw_sha256 {
                return Err(WorkerError::msg(format!(
                    "Original image size/SHA-256 mismatch: {relative}"
                )));
            }
            replace_file(&partial, &target)?;
            logger.println(&format!("  Verified and staged: {relative}"));
            Ok(())
        })();

        if copy_res.is_err() {
            let _ = fs::remove_file(&partial);
        }
        copy_res?;
    }

    Ok(paths)
}

pub struct BloatScanStatus {
    pub total: usize,
    pub downloaded: usize,
    pub bytes: u64,
    pub ready: bool,
}

pub fn inspect_downloads_detailed(
    manifest: &BloatManifest,
    destination: &Path,
    device: &str,
    kind: &str,
    region: &str,
    cancel: &CancelToken,
) -> Result<BloatScanStatus> {
    let paths = selected_paths(manifest, device, kind, region, false)?;
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for relative in &paths {
        cancel.check()?;
        let asset = &manifest.assets[&manifest.files[relative]];
        total_bytes = total_bytes.saturating_add(asset.raw_bytes);
        let path = destination.join(rel_from_bloat(relative)?);
        if matches_file(&path, asset.raw_bytes, &asset.raw_sha256, cancel)? {
            count += 1;
        }
    }
    Ok(BloatScanStatus {
        total: paths.len(),
        downloaded: count,
        bytes: total_bytes,
        ready: !paths.is_empty() && count == paths.len(),
    })
}

pub fn inspect_downloads(
    manifest: &BloatManifest,
    destination: &Path,
    device: &str,
    kind: &str,
    region: &str,
    cancel: &CancelToken,
) -> Result<(usize, usize)> {
    let status = inspect_downloads_detailed(manifest, destination, device, kind, region, cancel)?;
    Ok((status.downloaded, status.total))
}

pub fn run_materialize_cli(project_root: &Path, args: &[String]) -> i32 {
    let mut root: Option<PathBuf> = None;
    let mut cache: Option<PathBuf> = None;
    let mut destination: Option<PathBuf> = None;
    let mut source: Option<PathBuf> = None;
    let mut check_only = false;
    let mut local_only = false;
    let mut static_odm = false;
    let mut cancel_path: Option<PathBuf> = None;
    let mut device: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut region: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                i += 1;
                root = args.get(i).map(PathBuf::from);
            }
            "--cache" => {
                i += 1;
                cache = args.get(i).map(PathBuf::from);
            }
            "--destination" => {
                i += 1;
                destination = args.get(i).map(PathBuf::from);
            }
            "--source" => {
                i += 1;
                source = args.get(i).map(PathBuf::from);
            }
            "--check-only" => check_only = true,
            "--local-only" => local_only = true,
            "--static-odm" => static_odm = true,
            "--cancel" => {
                i += 1;
                cancel_path = args.get(i).map(PathBuf::from);
            }
            "--device" => {
                i += 1;
                device = args.get(i).cloned();
            }
            "--kind" => {
                i += 1;
                kind = args.get(i).cloned();
            }
            "--region" => {
                i += 1;
                region = args.get(i).cloned();
            }
            other => {
                eprintln!("ERROR: Unknown materialize argument: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (Some(root_p), Some(cache_p), Some(dev), Some(k), Some(reg)) =
        (root, cache, device, kind, region)
    else {
        eprintln!("ERROR: Missing required materialize arguments.");
        return 2;
    };
    if !matches!(
        k.as_str(),
        "Super Flasher" | "SuperHybrid Flasher" | "Regional Flasher" | "RegionalHybrid Flasher"
    ) {
        eprintln!("ERROR: Invalid flasher kind: {k}");
        return 2;
    }

    let cancel = CancelToken::new(cancel_path);
    let logger = Logger::new();

    let res = (|| -> Result<()> {
        let manifest = load_manifest(&root_p.join("bloat/assets-manifest.json"))?;
        if check_only {
            let default_bloat = root_p.join("bloat");
            let folder = source
                .as_deref()
                .or(destination.as_deref())
                .unwrap_or(&default_bloat);
            let (downloaded, total) =
                inspect_downloads(&manifest, folder, &dev, &k, &reg, &cancel)?;
            if total > 0 && downloaded != total {
                return Err(WorkerError::msg(format!(
                    "Local bloat files required: {downloaded}/{total} verified. Complete step 2 before building."
                )));
            }
            logger.println(&format!("Local bloat files verified: {total}"));
            return Ok(());
        }
        materialize(
            project_root,
            &root_p,
            &cache_p,
            &manifest,
            &dev,
            &k,
            &reg,
            destination.as_deref(),
            source.as_deref(),
            local_only,
            static_odm,
            &cancel,
            &logger,
        )?;
        Ok(())
    })();

    match res {
        Ok(()) => 0,
        Err(WorkerError::Cancelled(msg)) => {
            eprintln!("ERROR: {msg}");
            130
        }
        Err(WorkerError::Message(msg)) => {
            eprintln!("ERROR: {msg}");
            1
        }
    }
}
