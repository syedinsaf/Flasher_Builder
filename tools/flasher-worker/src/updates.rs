#![allow(dead_code)]

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::error::{Result, WorkerError};
use crate::http::{build_agent, which_binary};

pub const REPOSITORY: &str = "syedinsaf/Flasher_Builder";

#[derive(Clone, Debug, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub url: String,
    pub asset: String,
}

#[derive(Deserialize)]
struct GhAsset {
    name: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
    assets: Option<Vec<GhAsset>>,
}

pub fn version_key(tag: &str) -> Option<(u64, u64, u64)> {
    let trimmed = tag.strip_prefix('v').unwrap_or(tag);
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn asset_for_platform(platform: &str) -> Option<&'static str> {
    match platform {
        "linux" => Some("FlasherBuilder-linux-x86_64.tar.gz"),
        "win32" | "windows" => Some("FlasherBuilder-windows-x86_64.zip"),
        "darwin" | "macos" => Some("FlasherBuilder-macos-arm64.tar.gz"),
        _ => None,
    }
}

pub fn select_update(raw_json: &[u8], current: &str, platform: &str) -> Result<Option<UpdateInfo>> {
    let current_key = version_key(current)
        .ok_or_else(|| WorkerError::msg("This app version or platform cannot be checked for updates."))?;
    let asset_name = asset_for_platform(platform)
        .ok_or_else(|| WorkerError::msg("This app version or platform cannot be checked for updates."))?;
    let releases: Vec<GhRelease> = serde_json::from_slice(raw_json)
        .map_err(|_| WorkerError::msg("GitHub returned an invalid release list. Try checking again."))?;

    let mut best: Option<((u64, u64, u64), String)> = None;
    for rel in releases {
        if rel.draft.unwrap_or(false) || rel.prerelease.unwrap_or(false) {
            continue;
        }
        let Some(tag) = rel.tag_name else { continue };
        let Some(key) = version_key(&tag) else {
            continue;
        };
        let Some(assets) = rel.assets else { continue };
        let has_asset = assets
            .iter()
            .any(|a| a.state.as_deref() == Some("uploaded") && a.name.as_deref() == Some(asset_name));
        let has_sums = assets
            .iter()
            .any(|a| a.state.as_deref() == Some("uploaded") && a.name.as_deref() == Some("SHA256SUMS"));
        if key > current_key
            && has_asset
            && has_sums
            && best.as_ref().is_none_or(|(b_key, _)| key > *b_key)
        {
            best = Some((key, tag));
        }
    }

    Ok(best.map(|(_, tag)| UpdateInfo {
        url: format!("https://github.com/{REPOSITORY}/releases/tag/{tag}"),
        version: tag,
        asset: asset_name.to_string(),
    }))
}

pub fn check_for_updates(root: &Path, current: &str) -> Result<Option<UpdateInfo>> {
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let api_url = format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=100");
    let agent = build_agent(true, 20);
    let raw = match agent
        .get(&api_url)
        .header("User-Agent", "FlasherBuilder")
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(mut resp) => {
            let code = resp.status().as_u16();
            if (200..300).contains(&code) {
                let mut buf = Vec::new();
                resp.body_mut()
                    .as_reader()
                    .take((8 * 1024 * 1024 + 1) as u64)
                    .read_to_end(&mut buf)?;
                if buf.len() > 8 * 1024 * 1024 {
                    return Err(WorkerError::msg("GitHub returned an oversized release list."));
                }
                buf
            } else if matches!(code, 401 | 403 | 404) {
                fetch_via_gh(root, platform)?
            } else {
                return Err(WorkerError::msg(
                    "Update check unavailable. Try checking again later.",
                ));
            }
        }
        Err(_) => {
            return Err(WorkerError::msg(
                "Could not check for updates. Check your connection and try again.",
            ));
        }
    };
    select_update(&raw, current, platform)
}

fn fetch_via_gh(root: &Path, platform: &str) -> Result<Vec<u8>> {
    let suffix = if platform == "win32" { ".exe" } else { "" };
    let bundled = root.join("tools/github").join(format!("gh{suffix}"));
    let gh = if bundled.is_file() {
        bundled
    } else {
        which_binary("gh").ok_or_else(|| {
            WorkerError::msg("Update check unavailable. Check your connection or try again later.")
        })?
    };

    let mut cmd = Command::new(gh);
    cmd.args(["api", &format!("repos/{REPOSITORY}/releases?per_page=100")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().map_err(|_| {
        WorkerError::msg("Could not check for updates. Try again later.")
    })?;
    if !output.status.success() {
        return Err(WorkerError::msg(
            "Could not check for updates. Check your connection or try again later.",
        ));
    }
    Ok(output.stdout)
}
