use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::error::{Result, WorkerError};

pub fn coloros(device: &str, region: &str) -> bool {
    device == "X9U" || region == "CN"
}

pub fn template_subtree(device: &str, region: &str) -> &'static str {
    if coloros(device, region) {
        "cos"
    } else {
        "oos"
    }
}

pub fn image_folder(device: &str, region: &str) -> &'static str {
    if device == "X9U" {
        return "OTA_FILES_HERE";
    }
    if region == "CN" {
        "COS_FILES_HERE"
    } else {
        "OOS_FILES_HERE"
    }
}

pub fn tool_path(root: &Path, name: &str) -> PathBuf {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    root.join(name).join(format!("{name}{suffix}"))
}

pub struct Catalog {
    pub root: PathBuf,
    pub devices: HashMap<String, String>,
    pub device_order: Vec<String>,
    pub region_sizes: HashMap<String, (u64, u64)>,
    pub builders: HashMap<(String, String, String), String>,
    pub builder_order: Vec<(String, String, String)>,
}

impl Catalog {
    pub fn load(root: &Path) -> Result<Self> {
        let text = fs::read_to_string(root.join(".github/workflows/build_tools.yml"))?;
        let (_, after_dev) = text
            .split_once("declare -A DEV_MAP=(")
            .ok_or_else(|| WorkerError::msg("The workflow device/builder tables could not be read."))?;
        let (dev_block, _) = after_dev
            .split_once(')')
            .ok_or_else(|| WorkerError::msg("The workflow device/builder tables could not be read."))?;

        let kv_re = Regex::new(r#"\["([^"]+)"\]="([^"]+)""#).unwrap();
        let mut devices = HashMap::new();
        let mut device_order = Vec::new();
        for caps in kv_re.captures_iter(dev_block) {
            let name = caps[1].to_string();
            let code = caps[2].to_string();
            if !devices.contains_key(&name) {
                device_order.push(name.clone());
            }
            devices.insert(name, code);
        }

        let size_re = Regex::new(r#"\["([^"]+)"\]="(\d+) (\d+)""#).unwrap();
        let mut region_sizes = HashMap::new();
        for caps in size_re.captures_iter(&text) {
            let cn = caps[2].parse::<u64>().unwrap_or(0);
            let other = caps[3].parse::<u64>().unwrap_or(0);
            region_sizes.insert(caps[1].to_string(), (cn, other));
        }

        let bld_re = Regex::new(r#"BUILDER_MAP\["([^"]+)"\]="([^"]+)""#).unwrap();
        let mut builders = HashMap::new();
        let mut builder_order = Vec::new();
        for caps in bld_re.captures_iter(&text) {
            let parts: Vec<&str> = caps[1].split('|').collect();
            if parts.len() == 3 {
                let key = (
                    parts[0].to_string(),
                    parts[1].to_string(),
                    parts[2].to_string(),
                );
                if !builders.contains_key(&key) {
                    builder_order.push(key.clone());
                }
                builders.insert(key, format!("{}.sh", &caps[2]));
            }
        }

        if devices.is_empty() || builders.is_empty() {
            return Err(WorkerError::msg(
                "The workflow device/builder tables could not be read.",
            ));
        }

        Ok(Self {
            root: root.to_path_buf(),
            devices,
            device_order,
            region_sizes,
            builders,
            builder_order,
        })
    }

    pub fn types(&self, device: &str) -> Vec<String> {
        let Some(dev) = self.devices.get(device) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for (t, d, _) in &self.builder_order {
            if d == dev && seen.insert(t.clone()) {
                out.push(t.clone());
            }
        }
        out
    }

    pub fn regions(&self, device: &str, kind: &str) -> Vec<String> {
        let Some(dev) = self.devices.get(device) else {
            return Vec::new();
        };
        let mut available: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (t, d, r) in &self.builder_order {
            if t == kind && d == dev {
                available.insert(r.clone());
            }
        }
        let standard = ["GLO", "EU", "IN", "NA", "CN"];
        let has_extra = available.iter().any(|r| !standard.contains(&r.as_str()));
        if has_extra {
            let mut sorted: Vec<String> = available.into_iter().collect();
            sorted.sort();
            sorted
        } else {
            standard
                .iter()
                .filter(|&&r| available.contains(r))
                .map(|&r| r.to_string())
                .collect()
        }
    }

    pub fn super_size(&self, device_code: &str, region: &str) -> u64 {
        let pair = self.region_sizes.get(device_code).copied().unwrap_or((0, 0));
        if region == "CN" { pair.0 } else { pair.1 }
    }

    pub fn selection(&self, device: &str, kind: &str, region: &str) -> Result<(String, String, PathBuf)> {
        let Some(dev) = self.devices.get(device).cloned() else {
            return Err(WorkerError::msg(
                "This device, flasher type and region combination is unsupported.",
            ));
        };
        let Some(builder) = self
            .builders
            .get(&(kind.to_string(), dev.clone(), region.to_string()))
            .cloned()
        else {
            return Err(WorkerError::msg(
                "This device, flasher type and region combination is unsupported.",
            ));
        };
        let subtree = template_subtree(&dev, region);
        let template_kind = if kind.contains("Super") {
            "super"
        } else {
            "regional"
        };
        let template = self
            .root
            .join("flasher_scripts")
            .join(&dev)
            .join(subtree)
            .join(template_kind);
        if !template.is_dir() {
            return Err(WorkerError::msg(format!(
                "The workflow lists this combination, but its template is missing: {}",
                template.display()
            )));
        }
        if kind.contains("Hybrid") && !template.join("META-INF").is_dir() {
            return Err(WorkerError::msg(format!(
                "Hybrid recovery files are missing: {}",
                template.join("META-INF").display()
            )));
        }
        Ok((dev, builder, template))
    }
}
