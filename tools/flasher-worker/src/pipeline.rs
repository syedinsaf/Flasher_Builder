use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::avb::make_vbmeta_image;
use crate::bloat::{bloat_folder, load_manifest, materialize};
use crate::error::{
    CancelToken, Logger, Result, WorkerError, copy_chunked, remove_dir_all_if_exists, replace_file,
};
use crate::http::run_command;
use crate::layout::{image_folder, template_subtree, tool_path};

pub const SUPER_PARTS: &[&str] = &[
    "my_bigball",
    "my_carrier",
    "my_company",
    "my_engineering",
    "my_heytap",
    "my_manifest",
    "my_preload",
    "my_product",
    "my_region",
    "my_stock",
    "odm",
    "product",
    "system",
    "system_dlkm",
    "system_dlkm_gki",
    "system_dlkm_oki",
    "system_ext",
    "vendor",
    "vendor_dlkm",
];

pub const EXTRACT_TO_SUPER: &[&str] = &[
    "my_bigball",
    "my_carrier",
    "my_engineering",
    "my_heytap",
    "my_manifest",
    "my_product",
    "my_region",
    "my_stock",
    "odm",
    "product",
    "system",
    "system_dlkm",
    "system_ext",
    "vendor",
    "vendor_dlkm",
];

pub const TARGET_PARTS: &[&str] = &[
    "my_bigball",
    "my_carrier",
    "my_engineering",
    "my_heytap",
    "my_manifest",
    "my_product",
    "my_region",
    "my_stock",
    "system",
    "system_ext",
    "product",
];

pub const BASE_PARTS: &[&str] = &["odm", "system_dlkm", "vendor", "vendor_dlkm"];

pub fn copy_tree(src: &Path, dst: &Path, cancel: &CancelToken) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        cancel.check()?;
        let entry = entry?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if fs::metadata(&path)?.is_dir() {
            copy_tree(&path, &target, cancel)?;
        } else {
            copy_chunked(&path, &target, cancel)?;
        }
    }
    Ok(())
}

fn normalize_updater_scripts(dir: &Path) -> Result<()> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in fs::read_dir(&cur)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|s| s.to_str()) == Some("updater-script") {
                let bytes = fs::read(&path)?;
                let norm = replace_crlf(&bytes);
                fs::write(&path, norm)?;
            }
        }
    }
    Ok(())
}

pub fn replace_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn stage(
    project_root: &Path,
    assets: &Path,
    destination: &Path,
    dev: &str,
    kind: &str,
    region: &str,
    source: &Path,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<PathBuf> {
    let name = if region == "CN" {
        format!("{kind} CN")
    } else {
        kind.to_string()
    };
    let result = destination.join(name);
    let template = assets
        .join("flasher_scripts")
        .join(dev)
        .join(template_subtree(dev, region))
        .join(if kind.contains("Super") {
            "super"
        } else {
            "regional"
        });
    copy_tree(&template, &result, cancel)?;
    if dev == "X9U" && !kind.contains("Super") {
        let _ = remove_dir_all_if_exists(&result.join("META-INF"));
    }
    normalize_updater_scripts(&result)?;
    let platform_tools = assets.join("Platform-Tools");
    if platform_tools.is_dir() {
        copy_tree(&platform_tools, &result.join("Platform-Tools"), cancel)?;
    }

    let manifest_path = assets.join("bloat/assets-manifest.json");
    let paths: Vec<String> = if manifest_path.is_file() {
        let manifest = load_manifest(&manifest_path)?;
        let cache = source.join(".cache");
        materialize(
            project_root,
            assets,
            &cache,
            &manifest,
            dev,
            kind,
            region,
            None,
            Some(source),
            true,
            false,
            cancel,
            logger,
        )?
    } else {
        // Synthetic self-test fixtures (and legacy local image checkouts).
        let mut found = Vec::new();
        let dev_bloat = assets.join("bloat").join(dev);
        if dev_bloat.is_dir() {
            let mut stack = vec![dev_bloat];
            while let Some(cur) = stack.pop() {
                for entry in fs::read_dir(&cur)? {
                    let p = entry?.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().and_then(|s| s.to_str()) == Some("img")
                        && let Ok(rel) = p.strip_prefix(assets)
                    {
                        let posix = rel
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        found.push(posix);
                    }
                }
            }
        }
        // Keep the same selection filter as bloat::selected_paths without needing manifest hashes
        let main = bloat_folder(dev, kind, region);
        let prefix = format!("bloat/{dev}/");
        found
            .into_iter()
            .filter(|p| p.starts_with(&format!("{prefix}{main}/")))
            .collect()
    };

    let main = bloat_folder(dev, kind, region);
    for relative in paths {
        let parts: Vec<&str> = relative.split('/').collect();
        let file_name = parts.last().copied().unwrap_or("");
        if dev == "X9U" && file_name == "abl-16.0.6.img" {
            continue;
        }
        if parts.len() != 4 {
            continue;
        }
        let folder = parts[parts.len() - 2];
        let output = if folder == main {
            result.join(if kind.contains("Super") {
                "Super"
            } else {
                image_folder(dev, region)
            })
        } else if folder == "GLO_BLOAT" && region == "CN" {
            result.join("OOS_FILES_HERE")
        } else {
            result.join("COS_FILES_HERE")
        };
        fs::create_dir_all(&output)?;
        let src_file = parts.iter().fold(assets.to_path_buf(), |acc, s| acc.join(s));
        copy_chunked(&src_file, &output.join(file_name), cancel)?;
    }

    Ok(result)
}

pub fn image_size(path: &Path) -> Result<u64> {
    let mut f = File::open(path)?;
    let mut header = [0u8; 28];
    let n = f.read(&mut header)?;
    if n == 28 && u32::from_le_bytes(header[0..4].try_into().unwrap()) == 0xed26_ff3a {
        let major = u16::from_le_bytes(header[4..6].try_into().unwrap());
        let file_header = u16::from_le_bytes(header[8..10].try_into().unwrap());
        let chunk_header = u16::from_le_bytes(header[10..12].try_into().unwrap());
        let block_size = u32::from_le_bytes(header[12..16].try_into().unwrap()) as u64;
        let blocks = u32::from_le_bytes(header[16..20].try_into().unwrap()) as u64;
        if major != 1
            || file_header < 28
            || chunk_header < 12
            || block_size == 0
            || !block_size.is_multiple_of(512)
        {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(WorkerError::msg(format!(
                "Invalid Android sparse image: {name}"
            )));
        }
        return Ok(block_size * blocks);
    }
    Ok(fs::metadata(path)?.len())
}

pub fn pack_super(
    assets: &Path,
    directory: &Path,
    size: u64,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<()> {
    fs::create_dir_all(directory)?;
    for required in ["system", "vendor", "product"] {
        let path = directory.join(format!("{required}.img"));
        if !path.is_file() || fs::metadata(&path)?.len() == 0 {
            return Err(WorkerError::msg(format!(
                "Required partition missing: {}.img",
                required
            )));
        }
    }
    let group_size = size.checked_sub(4 * 1024 * 1024).filter(|&g| g > 0).ok_or_else(|| {
        WorkerError::msg("Invalid physical super partition size.")
    })?;

    let mut args = vec![
        String::from("--metadata-size"),
        String::from("65536"),
        String::from("--metadata-slots"),
        String::from("3"),
        String::from("--virtual-ab"),
        String::from("--super-name"),
        String::from("super"),
        String::from("--device"),
        format!("super:{size}"),
        String::from("--group"),
        format!("qti_dynamic_partitions_a:{group_size}"),
        String::from("--group"),
        format!("qti_dynamic_partitions_b:{group_size}"),
    ];

    let mut added = Vec::new();
    for name in SUPER_PARTS {
        let img = directory.join(format!("{name}.img"));
        if img.is_file() {
            let expanded = image_size(&img)?;
            args.push(String::from("--partition"));
            args.push(format!("{name}_a:readonly:{expanded}:qti_dynamic_partitions_a"));
            args.push(String::from("--image"));
            args.push(format!("{name}_a={name}.img"));
            added.push(*name);
        }
    }
    for name in added {
        args.push(String::from("--partition"));
        args.push(format!("{name}_b:readonly:0:qti_dynamic_partitions_b"));
    }
    args.push(String::from("--sparse"));
    args.push(String::from("--output"));
    args.push(String::from("super.img"));

    let lpmake = tool_path(assets, "lpmake");
    run_command(&lpmake, &args, Some(directory), &[("TMPDIR", ".")], cancel, logger)?;
    if !directory.join("super.img").is_file() {
        return Err(WorkerError::msg("lpmake did not create super.img."));
    }
    Ok(())
}

pub fn extract(
    assets: &Path,
    ota: &str,
    directory: &Path,
    partitions: Option<&[&str]>,
    strict: bool,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<PathBuf> {
    fs::create_dir_all(directory)?;
    let mut args = vec![
        String::from("--no-open"),
        String::from("--output-dir"),
        directory.display().to_string(),
        ota.to_string(),
    ];
    if let Some(parts) = partitions {
        args.push(String::from("--partitions"));
        args.push(parts.join(","));
    }
    if strict {
        args.push(String::from("--strict"));
        args.push(String::from("--threads"));
        args.push(String::from("8"));
    }
    let otaripper = tool_path(assets, "otaripper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&otaripper) {
            let mut perms = meta.permissions();
            if perms.mode() & 0o111 == 0 {
                perms.set_mode(perms.mode() | 0o111);
                let _ = fs::set_permissions(&otaripper, perms);
            }
        }
    }
    let parent = directory.parent().unwrap_or(directory);
    run_command(&otaripper, &args, Some(parent), &[], cancel, logger)?;

    let mut dirs = HashSet::new();
    let mut stack = vec![directory.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in fs::read_dir(&cur)? {
            let p = entry?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()) == Some("img")
                && let Some(parent_dir) = p.parent()
            {
                dirs.insert(parent_dir.to_path_buf());
            }
        }
    }
    if dirs.len() != 1 {
        return Err(WorkerError::msg(
            "OTA extraction did not produce one unambiguous image directory.",
        ));
    }
    Ok(dirs.into_iter().next().unwrap())
}

fn rename_dir_retry(src: &Path, dst: &Path) -> Result<()> {
    for attempt in 0..10 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 9 => {
                thread::sleep(Duration::from_millis(60));
            }
            Err(e) => return Err(WorkerError::from(e)),
        }
    }
    unreachable!()
}

#[allow(clippy::too_many_arguments)]
pub fn build_images(
    assets: &Path,
    result: &Path,
    download: &Path,
    dev: &str,
    kind: &str,
    region: &str,
    size: u64,
    builder: &str,
    odm: Option<&Path>,
    cancel: &CancelToken,
    logger: &Logger,
) -> Result<PathBuf> {
    let boot_dir = result.join(image_folder(dev, region));
    fs::create_dir_all(&boot_dir)?;
    let super_dir = result.join("Super");

    if builder == "BUILD_ACE6_OOS.sh" {
        let work = download.join(".ace6_oos_build");
        let base_ota = download.join("BASE.zip").display().to_string();
        let target_ota = download.join("OTA.zip").display().to_string();
        let base = extract(assets, &base_ota, &work.join("BASE"), None, false, cancel, logger)?;
        let target = extract(
            assets,
            &target_ota,
            &work.join("TARGET"),
            Some(TARGET_PARTS),
            false,
            cancel,
            logger,
        )?;
        fs::create_dir_all(&super_dir)?;
        let mut included = HashSet::new();
        for (dir, parts) in [(&target, TARGET_PARTS), (&base, BASE_PARTS)] {
            for name in parts {
                let file_name = format!("{name}.img");
                let img = dir.join(&file_name);
                if img.is_file() {
                    copy_chunked(&img, &super_dir.join(&file_name), cancel)?;
                    included.insert(file_name);
                }
            }
        }
        for name in ["vbmeta", "vbmeta_system", "vbmeta_vendor"] {
            let file_name = format!("{name}.img");
            let img = base.join(&file_name);
            if !img.is_file() {
                return Err(WorkerError::msg(format!("Missing BASE {file_name}")));
            }
            make_vbmeta_image(&boot_dir.join(&file_name), &[img], 3, 0, 0)?;
            included.insert(file_name);
        }
        for entry in fs::read_dir(&base)? {
            let img = entry?.path();
            if img.is_file() && img.extension().and_then(|s| s.to_str()) == Some("img") {
                let fname = img.file_name().unwrap().to_string_lossy().into_owned();
                if !included.contains(&fname) {
                    replace_file(&img, &boot_dir.join(&fname))?;
                }
            }
        }
        remove_dir_all_if_exists(&work)?;
    } else {
        let ota_str = download.join("OTA.zip").display().to_string();
        let images = extract(
            assets,
            &ota_str,
            &download.join("extracted_images"),
            None,
            false,
            cancel,
            logger,
        )?;
        if !images.join("boot.img").is_file() {
            return Err(WorkerError::msg("Full OTA boot.img missing."));
        }
        if kind.contains("Super") {
            fs::create_dir_all(&super_dir)?;
            if matches!(dev, "Ace5" | "Ace6T") && region != "CN" {
                let _ = fs::remove_file(images.join("odm.img"));
            }
            let super_list = if dev == "X9U" {
                SUPER_PARTS
            } else {
                EXTRACT_TO_SUPER
            };
            for name in super_list {
                let file_name = format!("{name}.img");
                let img = images.join(&file_name);
                if img.is_file() {
                    let dest = super_dir.join(&file_name);
                    if dev == "X9U" && dest.exists() {
                        let _ = fs::remove_file(&img);
                    } else {
                        replace_file(&img, &dest)?;
                    }
                }
            }
        }
        for entry in fs::read_dir(&images)? {
            let img = entry?.path();
            if img.is_file() {
                let fname = img.file_name().unwrap();
                let dest = boot_dir.join(fname);
                if dev == "X9U" && dest.exists() {
                    let _ = fs::remove_file(&img);
                } else {
                    replace_file(&img, &dest)?;
                }
            }
        }
        remove_dir_all_if_exists(&images)?;
    }

    if kind.contains("Super") {
        if dev == "Ace6T" && matches!(region, "IN" | "GLO") {
            let Some(odm_path) = odm.filter(|p| p.is_file() && fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)) else {
                return Err(WorkerError::msg(
                    "The patch-matched Ace 6T ODM image is missing. A static ODM will not be used.",
                ));
            };
            copy_chunked(odm_path, &super_dir.join("odm.img"), cancel)?;
        }
        pack_super(assets, &super_dir, size, cancel, logger)?;
        replace_file(&super_dir.join("super.img"), &result.join("super.img"))?;
        if dev == "X9U" {
            let super_size_file = result.join("META-INF/com/google/android/super-size");
            if let Some(p) = super_size_file.parent() {
                fs::create_dir_all(p)?;
            }
            fs::write(&super_size_file, format!("{size}\n"))?;
        }
        remove_dir_all_if_exists(&super_dir)?;
        for name in [
            "dtbo.img",
            "dtbo_patched.img",
            "dtbo_patcher.sh",
            "dtbo_patcher.py",
            "dtbo_patcher",
        ] {
            let _ = fs::remove_file(result.join(name));
        }
    }

    let final_dir = download.join(result.file_name().unwrap());
    rename_dir_retry(result, &final_dir)?;
    Ok(final_dir)
}
