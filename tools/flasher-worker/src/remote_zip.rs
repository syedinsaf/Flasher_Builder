use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};

use regex::Regex;
use ureq::Agent;

use crate::error::{CancelToken, Result, WorkerError};
use crate::http::build_agent;
use crate::zip_read::ZipReader;

const USER_AGENT: &str = "Dalvik/2.1.0 (Linux; U; Android 16; CPH2653 Build/AP3A.240617.008)";

pub struct RangeReader {
    url: String,
    agent: Agent,
    cancel: CancelToken,
    position: u64,
    length: u64,
    transferred: u64,
}

impl RangeReader {
    pub fn open(url: &str, cancel: CancelToken) -> Result<Self> {
        let agent = build_agent(true, 20);
        let mut reader = Self {
            url: url.to_string(),
            agent,
            cancel,
            position: 0,
            length: 0,
            transferred: 0,
        };
        let _ = reader.fetch_range(0, 0, true)?;
        Ok(reader)
    }

    fn fetch_range(&mut self, start: u64, end: u64, initial: bool) -> Result<Vec<u8>> {
        self.cancel.check()?;
        let size = end - start + 1;
        if size > 8 * 1024 * 1024 || self.transferred + size > 16 * 1024 * 1024 {
            return Err(WorkerError::msg(
                "Remote OTA metadata exceeds the selective-read limit.",
            ));
        }
        let resp = self
            .agent
            .get(&self.url)
            .header("User-Agent", USER_AGENT)
            .header("userId", "oplus-ota|15002017")
            .header("language", "en-US")
            .header("brand", "oneplus-exp")
            .header("Accept-Encoding", "identity")
            .header("Range", &format!("bytes={start}-{end}"))
            .call()
            .map_err(|e| WorkerError::msg(format!("Could not read remote OTA range: {e}")))?;

        if resp.status().as_u16() != 206 {
            return Err(WorkerError::msg(
                "The OTA server does not support HTTP ranges. ODM-only download cannot proceed.",
            ));
        }

        let content_range = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let re = Regex::new(r"^bytes (\d+)-(\d+)/(\d+)$").unwrap();
        let caps = re
            .captures(content_range)
            .ok_or_else(|| WorkerError::msg("The OTA server returned an incorrect byte range."))?;
        let got_start: u64 = caps[1].parse().unwrap_or(u64::MAX);
        let got_end: u64 = caps[2].parse().unwrap_or(u64::MAX);
        let total_len: u64 = caps[3].parse().unwrap_or(0);
        if got_start != start || got_end != end {
            return Err(WorkerError::msg(
                "The OTA server returned an incorrect byte range.",
            ));
        }
        if total_len <= end || (!initial && self.length != total_len) {
            return Err(WorkerError::msg(
                "The remote OTA changed during metadata verification.",
            ));
        }
        self.length = total_len;

        let mut body = Vec::with_capacity(size as usize);
        let mut reader = resp.into_body().into_reader().take(size + 1);
        reader.read_to_end(&mut body)?;
        self.cancel.check()?;
        if body.len() as u64 != size {
            return Err(WorkerError::msg(
                "The OTA server returned a truncated byte range.",
            ));
        }
        self.transferred += body.len() as u64;
        Ok(body)
    }
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length || buf.is_empty() {
            return Ok(0);
        }
        let avail = (self.length - self.position).min(buf.len() as u64);
        let end = self.position + avail - 1;
        let data = self
            .fetch_range(self.position, end, false)
            .map_err(io::Error::other)?;
        buf[..data.len()].copy_from_slice(&data);
        self.position += data.len() as u64;
        Ok(data.len())
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => self.position as i128 + d as i128,
            SeekFrom::End(d) => self.length as i128 + d as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Negative ZIP offset",
            ));
        }
        self.position = target as u64;
        Ok(self.position)
    }
}

pub fn ota_metadata(url: &str, cancel: &CancelToken) -> Result<HashMap<String, String>> {
    let reader = RangeReader::open(url, cancel.clone())?;
    let mut archive = ZipReader::open(reader)?;
    let payload = archive.get("payload.bin")?;
    if payload.compression_method != 0 {
        return Err(WorkerError::msg(
            "This OTA compresses payload.bin inside the ZIP and cannot be streamed selectively.",
        ));
    }
    let info = archive.get("META-INF/com/android/metadata")?;
    if info.uncompressed_size > 1024 * 1024 || info.compressed_size > 1024 * 1024 {
        return Err(WorkerError::msg("The OTA metadata is too large."));
    }
    let raw = archive.read_entry_bytes("META-INF/com/android/metadata", 1024 * 1024)?;
    let text = String::from_utf8(raw).map_err(|e| WorkerError::msg(e.to_string()))?;
    let fields: HashMap<String, String> = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let ota_type = fields.get("ota-type").map(String::as_str).unwrap_or("AB");
    if ota_type != "AB"
        || fields.get("pre-build").is_some_and(|v| !v.is_empty())
        || fields
            .get("pre-build-incremental")
            .is_some_and(|v| !v.is_empty())
    {
        return Err(WorkerError::msg(
            "The ODM source must be a full AB OTA, not an incremental update.",
        ));
    }
    Ok(fields)
}
