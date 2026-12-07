use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ureq::Agent;
use url::Url;

use crate::error::{Result, WorkerError, replace_file};
use crate::http::build_agent;

const SITE: &str = "https://roms.danielspringer.at/index.php?view=ota";
const API: &str = "https://roms.danielspringer.at/api/ota.php";
const NA_API: &str = "https://roms.danielspringer.at/api/na.php";
const TTL: f64 = 900.0;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

pub fn device_catalog_name(device: &str) -> Option<&'static str> {
    match device {
        "Oneplus 13" => Some("OP 13"),
        "Oneplus 13R" => Some("OP 13R"),
        "Oneplus 13S" => Some("OP 13S"),
        "Oneplus 13T" => Some("OP 13T"),
        "Oneplus 15" => Some("OP 15"),
        "Oneplus 15R" => Some("OP 15R"),
        "Oneplus 15T" => Some("OP 15T"),
        "Oneplus Ace 5" => Some("OP ACE 5"),
        "Oneplus Ace 5 Pro" => Some("OP ACE 5 PRO"),
        "Oneplus Ace 6" => Some("OP ACE 6"),
        "Oneplus Ace 6T" => Some("OP ACE 6T"),
        "Oneplus Pad 2 Pro" => Some("OP PAD2 PRO"),
        "Oneplus Pad 3" => Some("OP PAD3"),
        "Oneplus Pad 3 Pro" => Some("OP PAD3 PRO"),
        "Realme GT 7 Pro" => Some("Realme GT7 PRO"),
        "Realme NEO8" => Some("Realme NEO 8"),
        "OPPO Find X9 Ultra" => Some("OPPO FIND X9 ULTRA"),
        _ => None,
    }
}

pub fn uses_na_api(device: &str, region: &str) -> bool {
    let mapped = device_catalog_name(device).unwrap_or(device);
    region == "NA" && matches!(mapped, "OP 13" | "OP 15")
}

pub fn needs_matched_odm(device: &str, kind: &str, region: &str) -> bool {
    device == "Oneplus Ace 6T" && kind == "Super Flasher" && matches!(region, "IN" | "GLO")
}

pub fn targets(device: &str, kind: &str, region: &str) -> Result<HashMap<&'static str, (&'static str, String)>> {
    let mut map = HashMap::new();
    if needs_matched_odm(device, kind, region) {
        map.insert("ota", ("OP 15R", region.to_string()));
        return Ok(map);
    }
    if device == "Oneplus Ace 6" && kind == "SuperHybrid Flasher" && region == "IN" {
        map.insert("ota", ("OP 15R", String::from("IN")));
        map.insert("base", ("OP ACE 6", String::from("CN")));
        return Ok(map);
    }
    let Some(name) = device_catalog_name(device) else {
        return Err(WorkerError::msg("This device has no OTA catalog mapping."));
    };
    map.insert("ota", (name, region.to_string()));
    Ok(map)
}

pub fn patch_date(value: Option<&str>) -> Result<String> {
    let Some(s) = value else {
        return Err(WorkerError::msg(
            "A complete security patch date is required to match the ODM source.",
        ));
    };
    let re = Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap();
    if !re.is_match(s) {
        return Err(WorkerError::msg(
            "A complete security patch date is required to match the ODM source.",
        ));
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| WorkerError::msg("The security patch date is invalid."))?;
    Ok(s.to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub device: String,
    pub region: String,
    pub version: String,
    pub source_url: String,
    #[serde(default)]
    pub ota_version: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub security_patch: Option<String>,
    #[serde(default)]
    pub is_latest: Option<bool>,
    #[serde(default)]
    pub build_timestamp: Option<String>,
    #[serde(default)]
    pub package_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub md5: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogData {
    pub api_version: Value,
    pub releases: Vec<CatalogEntry>,
    #[serde(default)]
    pub count: Option<usize>,
    #[serde(default)]
    pub _stale: Option<bool>,
    #[serde(default)]
    pub _feed_errors: Option<HashMap<String, String>>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct CachedEnvelope {
    fetched_at: f64,
    #[serde(default)]
    etag: String,
    data: CatalogData,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn validate_catalog(raw: &Value) -> Result<CatalogData> {
    let obj = raw
        .as_object()
        .ok_or_else(|| WorkerError::msg("The OTA service returned an unsupported catalog format."))?;
    let api_ver_ok = match obj.get("api_version") {
        Some(Value::String(s)) => s == "1",
        Some(Value::Number(n)) => n.to_string() == "1",
        _ => false,
    };
    if !api_ver_ok || !obj.get("releases").is_some_and(Value::is_array) {
        return Err(WorkerError::msg(
            "The OTA service returned an unsupported catalog format.",
        ));
    }

    let data: CatalogData = serde_json::from_value(raw.clone())
        .map_err(|_| WorkerError::msg("The OTA catalog contains an incomplete release."))?;

    let mut ids = HashSet::new();
    for entry in &data.releases {
        if entry.id.is_empty()
            || entry.device.is_empty()
            || entry.region.is_empty()
            || entry.version.is_empty()
            || entry.source_url.is_empty()
        {
            return Err(WorkerError::msg(
                "The OTA catalog contains an incomplete release.",
            ));
        }
        let scheme_ok = Url::parse(&entry.source_url)
            .map(|u| matches!(u.scheme(), "http" | "https"))
            .unwrap_or(false);
        if !ids.insert(entry.id.clone()) || !scheme_ok {
            return Err(WorkerError::msg(
                "The OTA catalog contains an invalid release.",
            ));
        }
    }
    Ok(data)
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
enum VersionToken {
    Text(String),
    Num(u128),
}

fn natural_version_parts(version: &str) -> Vec<VersionToken> {
    let mut parts = Vec::new();
    let mut i = 0usize;
    let bytes = version.as_bytes();
    while i < bytes.len() {
        let is_digit = bytes[i].is_ascii_digit();
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() == is_digit {
            i += 1;
        }
        let slice = &version[start..i];
        if is_digit {
            if let Ok(n) = slice.parse::<u128>() {
                parts.push(VersionToken::Num(n));
            } else {
                parts.push(VersionToken::Text(slice.to_lowercase()));
            }
        } else {
            parts.push(VersionToken::Text(slice.to_lowercase()));
        }
    }
    parts
}

pub fn releases_for(data: &CatalogData, device: &str, region: &str) -> Vec<CatalogEntry> {
    let mut filtered: Vec<CatalogEntry> = data
        .releases
        .iter()
        .filter(|e| e.device == device && e.region == region)
        .cloned()
        .collect();
    filtered.sort_by(|a, b| {
        let key_a = (
            a.is_latest.unwrap_or(false),
            a.build_timestamp.as_deref().unwrap_or(""),
            natural_version_parts(&a.version),
        );
        let key_b = (
            b.is_latest.unwrap_or(false),
            b.build_timestamp.as_deref().unwrap_or(""),
            natural_version_parts(&b.version),
        );
        key_b.cmp(&key_a)
    });
    filtered
}

pub fn matching_odm(data: &CatalogData, target: &CatalogEntry) -> Result<CatalogEntry> {
    let patch = patch_date(target.security_patch.as_deref())?;
    let candidates = releases_for(data, "OP ACE 6T", "CN");
    candidates
        .into_iter()
        .find(|e| e.security_patch.as_deref() == Some(patch.as_str()))
        .ok_or_else(|| {
            WorkerError::msg(format!(
                "No Ace 6T CN OTA has security patch {patch}. Choose a target with an exact patch match; a different ODM will not be substituted."
            ))
        })
}

pub fn release_from_metadata(
    data: &CatalogData,
    device: &str,
    region: &str,
    metadata: &HashMap<String, String>,
) -> Result<CatalogEntry> {
    let values = ["version_name", "ota_version", "post-build-incremental", "post-build"]
        .into_iter()
        .map(|k| metadata.get(k).map(String::as_str).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let ver_re = Regex::new(r"\d+(?:\.\d+){2,4}").unwrap();
    let versions: HashSet<String> = ver_re
        .find_iter(&values)
        .map(|m| m.as_str().to_string())
        .collect();

    let mut matches = Vec::new();
    for entry in releases_for(data, device, region) {
        let by_ota_ver = entry
            .ota_version
            .as_deref()
            .is_some_and(|ov| !ov.is_empty() && values.contains(ov));
        let by_model_ver = entry.model.as_deref().is_some_and(|model| {
            !model.is_empty()
                && contains_token(&values, model)
                && ver_re
                    .find_iter(&entry.version)
                    .any(|m| versions.contains(m.as_str()))
        });
        if by_ota_ver || by_model_ver {
            matches.push(entry);
        }
    }
    if matches.len() != 1 {
        return Err(WorkerError::msg(
            "Could not identify this local OTA as an exact OnePlus 15R version for the selected region. Select its version in the catalog or use a matching full OTA.",
        ));
    }
    Ok(matches.into_iter().next().unwrap())
}

fn contains_token(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(needle) {
        let abs = start + idx;
        let left_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        let right_ok = haystack[abs + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn http_request(
    agent: &Agent,
    url: &str,
    form: Option<&[(&str, String)]>,
    headers: &[(&str, &str)],
) -> Result<(Option<Vec<u8>>, Option<String>)> {
    let mut resp = if let Some(fields) = form {
        let mut req = agent.post(url).header("User-Agent", "FlasherBuilder/1.0");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let pairs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        req.send_form(pairs)
            .map_err(|_| WorkerError::msg("Could not reach the OTA service. Check your connection and try again."))?
    } else {
        let mut req = agent.get(url).header("User-Agent", "FlasherBuilder/1.0");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.call()
            .map_err(|_| WorkerError::msg("Could not reach the OTA service. Check your connection and try again."))?
    };

    let code = resp.status().as_u16();
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if code == 304 {
        return Ok((None, etag));
    }
    if !(200..300).contains(&code) {
        return Err(WorkerError::msg(format!(
            "OTA service returned HTTP {code}. Try again later."
        )));
    }
    let mut body = Vec::new();
    resp.body_mut()
        .as_reader()
        .take((MAX_RESPONSE + 1) as u64)
        .read_to_end(&mut body)?;
    if body.len() > MAX_RESPONSE {
        return Err(WorkerError::msg(
            "The OTA service returned an oversized response.",
        ));
    }
    Ok((Some(body), etag))
}

fn load_feed(cache_dir: &Path, force: bool, na: bool) -> Result<CatalogData> {
    let path = cache_dir.join(if na { "na-catalog.json" } else { "catalog.json" });
    let mut cached: Option<CachedEnvelope> = None;
    if let Ok(text) = fs::read_to_string(&path)
        && let Ok(env) = serde_json::from_str::<CachedEnvelope>(&text)
        && let Ok(raw_val) = serde_json::to_value(&env.data)
        && validate_catalog(&raw_val).is_ok()
    {
        let age = now_secs() - env.fetched_at;
        if !force && (0.0..TTL).contains(&age) {
            return Ok(env.data);
        }
        cached = Some(env);
    }

    let agent = build_agent(true, 35);
    let url = if na { NA_API } else { API };
    let etag_hdr = cached.as_ref().map(|c| c.etag.as_str()).filter(|s| !s.is_empty());
    let mut req_headers = Vec::new();
    if let Some(tag) = etag_hdr {
        req_headers.push(("If-None-Match", tag));
    }

    match http_request(&agent, url, None, &req_headers) {
        Ok((maybe_body, resp_etag)) => {
            let data = match maybe_body {
                None => cached
                    .as_ref()
                    .map(|c| c.data.clone())
                    .ok_or_else(|| WorkerError::msg("The OTA service returned an empty catalog."))?,
                Some(body) => {
                    let parsed: Value = serde_json::from_slice(&body)
                        .map_err(|_| WorkerError::msg("The OTA service returned invalid JSON."))?;
                    validate_catalog(&parsed)?
                }
            };
            let envelope = CachedEnvelope {
                fetched_at: now_secs(),
                etag: resp_etag
                    .or_else(|| etag_hdr.map(str::to_string))
                    .unwrap_or_default(),
                data: data.clone(),
            };
            if fs::create_dir_all(cache_dir).is_ok() {
                let tmp = cache_dir.join(format!(".tmp-catalog-{}.json", std::process::id()));
                if let Ok(json_bytes) = serde_json::to_vec(&envelope)
                    && fs::write(&tmp, json_bytes).is_ok()
                {
                    let _ = replace_file(&tmp, &path);
                }
                let _ = fs::remove_file(&tmp);
            }
            Ok(data)
        }
        Err(err) => {
            if let Some(mut env) = cached {
                env.data._stale = Some(true);
                return Ok(env.data);
            }
            Err(err)
        }
    }
}

pub fn load_catalog(cache_dir: &Path, force: bool, na: bool) -> Result<CatalogData> {
    if !na {
        return load_feed(cache_dir, force, false);
    }
    let mut feeds: HashMap<&str, CatalogData> = HashMap::new();
    let mut errors: HashMap<String, String> = HashMap::new();
    for (name, dedicated) in [("na", true), ("regular", false)] {
        match load_feed(cache_dir, force, dedicated) {
            Ok(data) => {
                feeds.insert(name, data);
            }
            Err(e) => {
                errors.insert(name.to_string(), e.to_string());
            }
        }
    }
    if feeds.is_empty() {
        return Err(WorkerError::msg(
            errors
                .get("na")
                .cloned()
                .unwrap_or_else(|| String::from("Could not load NA OTA catalog.")),
        ));
    }

    let mut data = feeds.get("na").cloned().unwrap_or(CatalogData {
        api_version: Value::String(String::from("1")),
        releases: Vec::new(),
        count: None,
        _stale: None,
        _feed_errors: None,
        extra: HashMap::new(),
    });
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    if let Some(na_feed) = feeds.get("na") {
        for entry in &na_feed.releases {
            if uses_na_api(&entry.device, &entry.region) && seen.insert(entry.id.clone()) {
                entries.push(entry.clone());
            }
        }
    }
    if let Some(reg_feed) = feeds.get("regular") {
        for entry in &reg_feed.releases {
            if entry.device == "OP 15" && entry.region == "NA" && seen.insert(entry.id.clone()) {
                entries.push(entry.clone());
            }
        }
    }
    if data.count.is_some() {
        data.count = Some(entries.len());
    }
    data.releases = entries;
    if feeds.values().any(|f| f._stale == Some(true)) {
        data._stale = Some(true);
    }
    if !errors.is_empty() {
        data._feed_errors = Some(errors);
    }
    Ok(data)
}

pub fn find_release(
    cache_dir: &Path,
    release_id: &str,
    device: &str,
    region: &str,
) -> Result<CatalogEntry> {
    let data = load_catalog(cache_dir, false, uses_na_api(device, region))?;
    releases_for(&data, device, region)
        .into_iter()
        .find(|e| e.id == release_id)
        .ok_or_else(|| {
            WorkerError::msg(
                "The selected OTA version is no longer listed for this device/region. Fetch versions again.",
            )
        })
}

fn unescape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "quot" => Some('"'),
                "apos" => Some('\''),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn parse_tag_attrs(tag_body: &str) -> HashMap<String, String> {
    let mut attrs = HashMap::new();
    let bytes = tag_body.as_bytes();
    let mut i = 0;
    // Skip tag name
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'>' {
            i += 1;
        }
        let name = tag_body[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let raw_val = &tag_body[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                attrs.insert(name, unescape_html(raw_val));
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                attrs.insert(name, unescape_html(&tag_body[val_start..i]));
            }
        } else if !name.is_empty() {
            attrs.insert(name, String::new());
        }
    }
    attrs
}

struct OtaPage {
    devices: HashMap<String, HashMap<String, Vec<String>>>,
    result: HashMap<String, String>,
}

fn parse_ota_page(body: &[u8]) -> Result<OtaPage> {
    let html = std::str::from_utf8(body)
        .map_err(|_| WorkerError::msg("The OTA website returned an unreadable page."))?;
    let mut devices: HashMap<String, HashMap<String, Vec<String>>> = HashMap::new();
    let mut result: HashMap<String, String> = HashMap::new();

    let mut pos = 0usize;
    while let Some(lt) = html[pos..].find('<') {
        let tag_start = pos + lt + 1;
        let bytes = html.as_bytes();
        let mut i = tag_start;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let body_str = &html[tag_start..i];
        if !body_str.starts_with('/') && !body_str.starts_with('!') {
            let attrs = parse_tag_attrs(body_str);
            if attrs.get("id").map(String::as_str) == Some("device")
                && let Some(raw_dev) = attrs.get("data-devices")
            {
                devices = serde_json::from_str(raw_dev)
                    .map_err(|_| WorkerError::msg("The OTA website returned an unreadable page."))?;
            } else if attrs.get("id").map(String::as_str) == Some("resultBox") {
                result = attrs;
            }
        }
        pos = i + 1;
    }
    Ok(OtaPage { devices, result })
}

pub fn usable_link(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.path().ends_with("/downloadCheck")
    {
        return false;
    }
    let now = now_secs();
    for (k, v) in parsed.query_pairs() {
        if matches!(k.as_ref(), "x-oss-expires" | "Expires" | "expires") {
            return v.parse::<f64>().map(|exp| exp > now + 120.0).unwrap_or(false);
        }
    }
    true
}

pub fn resolve_link(entry: &CatalogEntry) -> Result<String> {
    let source = &entry.source_url;
    if let Ok(parts) = Url::parse(source) {
        let na_host = Url::parse(NA_API).ok().and_then(|u| u.host_str().map(str::to_string));
        if uses_na_api(&entry.device, &entry.region)
            && entry.package_type.as_deref() == Some("reconstructed_full")
            && parts.scheme() == "https"
            && parts.host_str().map(str::to_string) == na_host
            && parts.path() == "/download.php"
            && usable_link(source)
        {
            return Ok(source.clone());
        }
        let has_sig = parts.query_pairs().any(|(k, _)| {
            matches!(
                k.as_ref(),
                "Expires" | "expires" | "x-oss-expires" | "Signature" | "x-oss-signature"
            )
        });
        if parts.path().to_ascii_lowercase().ends_with(".zip") && !has_sig && usable_link(source) {
            return Ok(source.clone());
        }
    }

    let agent = build_agent(true, 35);
    let (site_body, _) = http_request(&agent, SITE, None, &[])?;
    let page = parse_ota_page(&site_body.unwrap_or_default())?;
    let versions = page
        .devices
        .get(&entry.device)
        .and_then(|m| m.get(&entry.region))
        .ok_or_else(|| {
            WorkerError::msg("This version is no longer available on the OTA website. Fetch versions again.")
        })?;
    let index = versions
        .iter()
        .position(|v| v == &entry.version)
        .ok_or_else(|| {
            WorkerError::msg("This version is no longer available on the OTA website. Fetch versions again.")
        })?;

    let post_fields = [
        ("device", entry.device.clone()),
        ("region", entry.region.clone()),
        ("version_index", index.to_string()),
    ];
    let (res_body, _) = http_request(&agent, SITE, Some(&post_fields), &[])?;
    let result = parse_ota_page(&res_body.unwrap_or_default())?.result;

    if result.get("data-link-ready").map(String::as_str) == Some("1")
        && let Some(url) = result.get("data-url")
        && usable_link(url)
    {
        return Ok(url.clone());
    }
    if let (Some(key), Some(csrf)) = (result.get("data-ota-key"), result.get("data-csrf"))
        && !key.is_empty()
        && !csrf.is_empty()
    {
        let json_url = format!("{SITE}&ota_action=resolve_json");
        let fields = [("k", key.clone()), ("csrf", csrf.clone())];
        let (json_body, _) = http_request(&agent, &json_url, Some(&fields), &[])?;
        let data: Value = serde_json::from_slice(&json_body.unwrap_or_default())
            .map_err(|_| WorkerError::msg("The OTA website returned an invalid link response."))?;
        if data.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(url) = data.get("url").and_then(Value::as_str)
            && usable_link(url)
        {
            return Ok(url.to_string());
        }
    }

    Err(WorkerError::msg(
        "The OTA website could not provide a fresh download link. Try another version or retry later.",
    ))
}
