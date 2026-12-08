use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::bloat::{BloatManifest, selected_paths};
use crate::error::{Result, WorkerError, canonicalize_clean};

#[derive(Clone, Debug)]
pub struct DeletionPlan {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub cache: Vec<PathBuf>,
    pub bytes: u64,
}

fn is_reparse_or_symlink(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink(),
        Err(_) => false,
    }
}

fn local_file(root: &Path, relative: &str) -> Result<PathBuf> {
    let resolved = canonicalize_clean(root);
    if resolved != root || is_reparse_or_symlink(root) {
        return Err(WorkerError::msg(
            "The bloat folder changed or is now linked. Choose its real location before deleting.",
        ));
    }
    if relative.is_empty() || relative.starts_with('/') || relative.contains('\\') || relative.contains(':') {
        return Err(WorkerError::msg("Invalid local bloat path."));
    }
    let mut path = root.to_path_buf();
    for seg in relative.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(WorkerError::msg("Invalid local bloat path."));
        }
        path.push(Component::Normal(seg.as_ref()));
        if is_reparse_or_symlink(&path) {
            return Err(WorkerError::msg(format!(
                "Cannot delete through linked folders or files: {}",
                path.display()
            )));
        }
    }
    if path.exists() && !path.is_file() {
        return Err(WorkerError::msg(format!(
            "Expected a bloat file, but found a folder: {}",
            path.display()
        )));
    }
    Ok(path)
}

pub fn plan_deletion(
    manifest: &BloatManifest,
    destination: &Path,
    device: &str,
    kind: &str,
    region: &str,
) -> Result<DeletionPlan> {
    let root = canonicalize_clean(destination);
    let selected: Vec<String> = selected_paths(manifest, device, kind, region, false)?;
    let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();

    let mut files = Vec::new();
    for relative in &selected {
        let rel = relative
            .strip_prefix("bloat/")
            .ok_or_else(|| WorkerError::msg("Invalid local bloat path."))?;
        let path = local_file(&root, rel)?;
        if path.is_file() {
            files.push(path);
        }
    }

    let mut keys: HashSet<&str> = HashSet::new();
    for rel in &selected {
        if let Some(k) = manifest.files.get(rel) {
            keys.insert(k.as_str());
        }
    }

    let mut cache = Vec::new();
    for key in keys {
        let other_local = manifest.files.iter().any(|(p, sha)| {
            sha == key
                && !selected_set.contains(p.as_str())
                && p.strip_prefix("bloat/")
                    .map(|r| root.join(r).exists())
                    .unwrap_or(false)
        });
        if other_local {
            continue;
        }
        if let Some(asset) = manifest.assets.get(key) {
            let suffix = if asset.encoding == "gzip" {
                ".img.gz"
            } else {
                ".img"
            };
            let path = local_file(&root, &format!(".cache/{}{suffix}", asset.sha256))?;
            if path.is_file() {
                cache.push(path);
            }
        }
    }

    let mut bytes = 0u64;
    for p in files.iter().chain(cache.iter()) {
        bytes = bytes.saturating_add(fs::metadata(p)?.len());
    }

    Ok(DeletionPlan {
        root,
        files,
        cache,
        bytes,
    })
}

pub fn delete_bloat(plan: &DeletionPlan) -> Result<()> {
    let mut validated = Vec::with_capacity(plan.files.len() + plan.cache.len());
    for p in plan.files.iter().chain(plan.cache.iter()) {
        let rel = p
            .strip_prefix(&plan.root)
            .map_err(|_| WorkerError::msg("Invalid local bloat path."))?;
        let posix = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        validated.push(local_file(&plan.root, &posix)?);
    }
    for path in &validated {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    for path in &validated {
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if dir == plan.root {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    Ok(())
}
