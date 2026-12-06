use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::{Compress, Compression, FlushCompress, Status};
use rayon::prelude::*;
use sha2::{Digest, Sha256};

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATED: u16 = 8;
const FLAG_UTF8: u16 = 0x0800;

const VERSION_MADE_BY_UNIX_45: u16 = (3 << 8) | 45;
const VERSION_NEEDED_20: u16 = 20;
const VERSION_NEEDED_45: u16 = 45;

const LFH_ZIP64_THRESHOLD: u64 = 0xF000_0000; // 3.75 GiB
const ZIP32_LIMIT: u64 = u32::MAX as u64;

const CHUNK_SIZE: usize = 2 * 1024 * 1024; // 2 MiB per parallel DEFLATE block
const SMALL_FILE_LIMIT: u64 = CHUNK_SIZE as u64;
const SMALL_BATCH_BYTES: u64 = 32 * 1024 * 1024;
const IO_BUF_SIZE: usize = 4 * 1024 * 1024;
const PROGRESS_STEP_BYTES: u64 = 512 * 1024 * 1024;

const EXECUTABLE_NAMES: &[&str] = &[
    "update-binary",
    "aera-installer",
    "pack_super",
    "unpack_super",
    "pack_super_regional",
    "volprompt",
];

struct Config {
    source_dir: PathBuf,
    dest_zip: PathBuf,
    level: u32,
    threads: usize,
    cancel_file: Option<PathBuf>,
    write_sha256: bool,
}

struct SourceEntry {
    abs_path: PathBuf,
    rel_posix: String,
    size: u64,
    dos_time: u16,
    dos_date: u16,
    external_attr: u32,
}

struct CentralDirRecord {
    name_bytes: Vec<u8>,
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    external_attr: u32,
    local_header_offset: u64,
}

#[derive(Debug)]
enum ZipError {
    Cancelled,
    Io(io::Error),
    Message(String),
}

impl From<io::Error> for ZipError {
    fn from(err: io::Error) -> Self {
        ZipError::Io(err)
    }
}

impl From<flate2::CompressError> for ZipError {
    fn from(err: flate2::CompressError) -> Self {
        ZipError::Message(format!("DEFLATE compression error: {err}"))
    }
}

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut level: u32 = 3;
    let mut threads: usize = 0;
    let mut cancel_file: Option<PathBuf> = None;
    let mut write_sha256 = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                return Err(String::from(
                    "Usage: fastzip <SOURCE_DIR> <DEST_ZIP> [--level 0..9] [--threads N] [--cancel PATH] [--no-sha256]",
                ));
            }
            "-V" | "--version" => {
                println!("fastzip {}", env!("CARGO_PKG_VERSION"));
                process::exit(0);
            }
            "--level" => {
                i += 1;
                let val = args.get(i).ok_or("--level requires a value")?;
                level = val
                    .parse::<u32>()
                    .map_err(|_| format!("Invalid --level value: {val}"))?;
                if level > 9 {
                    return Err(format!("--level must be between 0 and 9, got {level}"));
                }
            }
            "--threads" => {
                i += 1;
                let val = args.get(i).ok_or("--threads requires a value")?;
                threads = val
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid --threads value: {val}"))?;
            }
            "--cancel" => {
                i += 1;
                let val = args.get(i).ok_or("--cancel requires a path")?;
                cancel_file = Some(PathBuf::from(val));
            }
            "--no-sha256" => {
                write_sha256 = false;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("Unknown flag: {flag}"));
            }
            arg => positional.push(arg.to_string()),
        }
        i += 1;
    }

    if positional.len() != 2 {
        return Err(String::from(
            "Usage: fastzip <SOURCE_DIR> <DEST_ZIP> [--level 0..9] [--threads N] [--cancel PATH] [--no-sha256]",
        ));
    }

    Ok(Config {
        source_dir: PathBuf::from(&positional[0]),
        dest_zip: PathBuf::from(&positional[1]),
        level,
        threads,
        cancel_file,
        write_sha256,
    })
}

#[inline]
fn check_cancel(cancel_file: Option<&Path>, cancelled_flag: &AtomicBool) -> Result<(), ZipError> {
    if cancelled_flag.load(Ordering::Relaxed) {
        return Err(ZipError::Cancelled);
    }
    if let Some(marker) = cancel_file
        && marker.exists()
    {
        cancelled_flag.store(true, Ordering::Relaxed);
        return Err(ZipError::Cancelled);
    }
    Ok(())
}

fn system_time_to_dos(mtime: SystemTime) -> (u16, u16) {
    let secs = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => return (0, 0x0021), // 1980-01-01 00:00:00
    };
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u16;
    let minute = ((rem % 3600) / 60) as u16;
    let second = ((rem % 60) / 2) as u16;

    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = y + if m <= 2 { 1 } else { 0 };

    if year < 1980 {
        return (0, 0x0021);
    }
    let clamped_year = (year.min(2107) - 1980) as u16;
    let dos_time = (hour << 11) | (minute << 5) | second;
    let dos_date = (clamped_year << 9) | (m << 5) | d;
    (dos_time, dos_date)
}

fn is_executable_entry(path: &Path) -> io::Result<bool> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    if ext.as_deref() == Some("sh") {
        return Ok(true);
    }
    if let Some(name) = path.file_name().and_then(|s| s.to_str())
        && EXECUTABLE_NAMES.contains(&name)
    {
        return Ok(true);
    }
    if matches!(ext.as_deref(), Some("img") | Some("zip")) {
        return Ok(false);
    }
    let mut f = File::open(path)?;
    let mut magic = [0u8; 4];
    let n = f.read(&mut magic)?;
    Ok(n == 4 && &magic == b"\x7fELF")
}

fn should_store_uncompressed(path: &Path, size: u64, level: u32) -> bool {
    if level == 0 || size == 0 {
        return level == 0;
    }
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("zip" | "gz" | "xz" | "zst" | "7z" | "lz4" | "bz2")
    )
}

fn collect_entries(source_dir: &Path) -> Result<Vec<SourceEntry>, ZipError> {
    let mut entries = Vec::new();
    let mut stack = vec![source_dir.to_path_buf()];

    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(&dir)? {
            let entry = item?;
            let path = entry.path();
            let meta = fs::metadata(&path)?;
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(source_dir)
                    .map_err(|e| ZipError::Message(e.to_string()))?;
                let rel_posix = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let (dos_time, dos_date) = meta
                    .modified()
                    .map(system_time_to_dos)
                    .unwrap_or((0, 0x0021));
                let exec = is_executable_entry(&path)?;
                let mode: u32 = if exec { 0o100755 } else { 0o100644 };
                entries.push(SourceEntry {
                    abs_path: path,
                    rel_posix,
                    size: meta.len(),
                    dos_time,
                    dos_date,
                    external_attr: mode << 16,
                });
            }
        }
    }

    entries.sort_by(|a, b| a.rel_posix.as_bytes().cmp(b.rel_posix.as_bytes()));
    Ok(entries)
}

// GF(2) CRC-32 combination ported from zlib's crc32_combine_.
fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut idx = 0usize;
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[idx];
        }
        vec >>= 1;
        idx += 1;
    }
    sum
}

fn gf2_matrix_square(square: &mut [u32; 32], mat: &[u32; 32]) {
    for n in 0..32 {
        square[n] = gf2_matrix_times(mat, mat[n]);
    }
}

fn crc32_combine(mut crc1: u32, crc2: u32, mut len2: u64) -> u32 {
    if len2 == 0 {
        return crc1;
    }
    let mut even = [0u32; 32];
    let mut odd = [0u32; 32];
    odd[0] = 0xedb8_8320;
    let mut row = 1u32;
    for slot in &mut odd[1..] {
        *slot = row;
        row <<= 1;
    }
    gf2_matrix_square(&mut even, &odd);
    gf2_matrix_square(&mut odd, &even);

    loop {
        gf2_matrix_square(&mut even, &odd);
        if (len2 & 1) != 0 {
            crc1 = gf2_matrix_times(&even, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
        gf2_matrix_square(&mut odd, &even);
        if (len2 & 1) != 0 {
            crc1 = gf2_matrix_times(&odd, crc1);
        }
        len2 >>= 1;
        if len2 == 0 {
            break;
        }
    }
    crc1 ^ crc2
}

fn compress_raw_deflate_chunk(
    input: &[u8],
    level: u32,
    is_last: bool,
) -> Result<(Vec<u8>, u32), ZipError> {
    let crc = crc32fast::hash(input);
    let mut comp = Compress::new(Compression::new(level), false);
    let initial_cap = input.len() + (input.len() / 512) + 128;
    let mut out = Vec::with_capacity(initial_cap);
    let flush = if is_last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };

    loop {
        let before_in = comp.total_in() as usize;
        if out.capacity() == out.len() {
            out.reserve(64 * 1024);
        }
        let status = comp.compress_vec(&input[before_in..], &mut out, flush)?;
        let consumed_all = (comp.total_in() as usize) == input.len();
        match status {
            Status::StreamEnd => break,
            Status::BufError => {
                out.reserve(64 * 1024);
            }
            Status::Ok => {
                if consumed_all && out.len() < out.capacity() {
                    if is_last {
                        // Continue draining with Finish until StreamEnd.
                        continue;
                    }
                    break;
                }
            }
        }
    }

    Ok((out, crc))
}

struct LocalHeader<'a> {
    name_bytes: &'a [u8],
    flags: u16,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    zip64: bool,
}

fn build_local_header(lh: &LocalHeader<'_>) -> Vec<u8> {
    let extra_len: u16 = if lh.zip64 { 20 } else { 0 };
    let mut buf = Vec::with_capacity(30 + lh.name_bytes.len() + extra_len as usize);
    buf.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
    buf.extend_from_slice(
        &(if lh.zip64 {
            VERSION_NEEDED_45
        } else {
            VERSION_NEEDED_20
        })
        .to_le_bytes(),
    );
    buf.extend_from_slice(&lh.flags.to_le_bytes());
    buf.extend_from_slice(&lh.method.to_le_bytes());
    buf.extend_from_slice(&lh.dos_time.to_le_bytes());
    buf.extend_from_slice(&lh.dos_date.to_le_bytes());
    buf.extend_from_slice(&lh.crc32.to_le_bytes());
    if lh.zip64 {
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
    } else {
        buf.extend_from_slice(&(lh.compressed_size as u32).to_le_bytes());
        buf.extend_from_slice(&(lh.uncompressed_size as u32).to_le_bytes());
    }
    buf.extend_from_slice(&(lh.name_bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(&extra_len.to_le_bytes());
    buf.extend_from_slice(lh.name_bytes);
    if lh.zip64 {
        buf.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(&lh.uncompressed_size.to_le_bytes());
        buf.extend_from_slice(&lh.compressed_size.to_le_bytes());
    }
    buf
}

fn write_central_directory_and_eocd<W: Write>(
    writer: &mut W,
    records: &[CentralDirRecord],
    cd_offset: u64,
) -> Result<(), ZipError> {
    let mut cd_size: u64 = 0;

    for rec in records {
        let need_uncomp = rec.uncompressed_size >= ZIP32_LIMIT;
        let need_comp = rec.compressed_size >= ZIP32_LIMIT;
        let need_offset = rec.local_header_offset >= ZIP32_LIMIT;
        let mut extra_data = Vec::with_capacity(28);
        if need_uncomp || need_comp || need_offset {
            let mut payload = Vec::with_capacity(24);
            if need_uncomp {
                payload.extend_from_slice(&rec.uncompressed_size.to_le_bytes());
            }
            if need_comp {
                payload.extend_from_slice(&rec.compressed_size.to_le_bytes());
            }
            if need_offset {
                payload.extend_from_slice(&rec.local_header_offset.to_le_bytes());
            }
            extra_data.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
            extra_data.extend_from_slice(&(payload.len() as u16).to_le_bytes());
            extra_data.extend_from_slice(&payload);
        }

        let version_needed = if extra_data.is_empty() {
            VERSION_NEEDED_20
        } else {
            VERSION_NEEDED_45
        };

        let mut hdr = Vec::with_capacity(46 + rec.name_bytes.len() + extra_data.len());
        hdr.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
        hdr.extend_from_slice(&VERSION_MADE_BY_UNIX_45.to_le_bytes());
        hdr.extend_from_slice(&version_needed.to_le_bytes());
        hdr.extend_from_slice(&rec.flags.to_le_bytes());
        hdr.extend_from_slice(&rec.method.to_le_bytes());
        hdr.extend_from_slice(&rec.dos_time.to_le_bytes());
        hdr.extend_from_slice(&rec.dos_date.to_le_bytes());
        hdr.extend_from_slice(&rec.crc32.to_le_bytes());
        hdr.extend_from_slice(
            &(if need_comp {
                u32::MAX
            } else {
                rec.compressed_size as u32
            })
            .to_le_bytes(),
        );
        hdr.extend_from_slice(
            &(if need_uncomp {
                u32::MAX
            } else {
                rec.uncompressed_size as u32
            })
            .to_le_bytes(),
        );
        hdr.extend_from_slice(&(rec.name_bytes.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&(extra_data.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // comment len
        hdr.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        hdr.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        hdr.extend_from_slice(&rec.external_attr.to_le_bytes());
        hdr.extend_from_slice(
            &(if need_offset {
                u32::MAX
            } else {
                rec.local_header_offset as u32
            })
            .to_le_bytes(),
        );
        hdr.extend_from_slice(&rec.name_bytes);
        hdr.extend_from_slice(&extra_data);

        writer.write_all(&hdr)?;
        cd_size += hdr.len() as u64;
    }

    let count = records.len() as u64;
    let need_zip64_eocd =
        count >= u16::MAX as u64 || cd_size >= ZIP32_LIMIT || cd_offset >= ZIP32_LIMIT;

    if need_zip64_eocd {
        let zip64_eocd_offset = cd_offset + cd_size;
        let mut z64 = Vec::with_capacity(56);
        z64.extend_from_slice(&ZIP64_EOCD_SIG.to_le_bytes());
        z64.extend_from_slice(&44u64.to_le_bytes());
        z64.extend_from_slice(&VERSION_MADE_BY_UNIX_45.to_le_bytes());
        z64.extend_from_slice(&VERSION_NEEDED_45.to_le_bytes());
        z64.extend_from_slice(&0u32.to_le_bytes()); // disk
        z64.extend_from_slice(&0u32.to_le_bytes()); // cd start disk
        z64.extend_from_slice(&count.to_le_bytes());
        z64.extend_from_slice(&count.to_le_bytes());
        z64.extend_from_slice(&cd_size.to_le_bytes());
        z64.extend_from_slice(&cd_offset.to_le_bytes());
        writer.write_all(&z64)?;

        let mut loc = Vec::with_capacity(20);
        loc.extend_from_slice(&ZIP64_EOCD_LOCATOR_SIG.to_le_bytes());
        loc.extend_from_slice(&0u32.to_le_bytes());
        loc.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        loc.extend_from_slice(&1u32.to_le_bytes());
        writer.write_all(&loc)?;
    }

    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&EOCD_SIG.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    let count16 = if count >= u16::MAX as u64 {
        u16::MAX
    } else {
        count as u16
    };
    eocd.extend_from_slice(&count16.to_le_bytes());
    eocd.extend_from_slice(&count16.to_le_bytes());
    eocd.extend_from_slice(
        &(if cd_size >= ZIP32_LIMIT {
            u32::MAX
        } else {
            cd_size as u32
        })
        .to_le_bytes(),
    );
    eocd.extend_from_slice(
        &(if cd_offset >= ZIP32_LIMIT {
            u32::MAX
        } else {
            cd_offset as u32
        })
        .to_le_bytes(),
    );
    eocd.extend_from_slice(&0u16.to_le_bytes());
    writer.write_all(&eocd)?;
    Ok(())
}

struct SmallEntryResult {
    name_bytes: Vec<u8>,
    method: u16,
    crc: u32,
    payload: Vec<u8>,
}

struct ChunkResult {
    compressed: Vec<u8>,
    crc: u32,
    raw_len: usize,
}

struct ProgressState<'a> {
    cancel_file: Option<&'a Path>,
    cancelled_flag: &'a AtomicBool,
    bytes_done: u64,
    next_progress: u64,
    total_bytes: u64,
}

impl ProgressState<'_> {
    fn check_cancel(&self) -> Result<(), ZipError> {
        check_cancel(self.cancel_file, self.cancelled_flag)
    }

    fn advance(&mut self, delta: u64) {
        self.bytes_done += delta;
        if self.total_bytes >= PROGRESS_STEP_BYTES && self.bytes_done >= self.next_progress {
            let pct = (self.bytes_done * 100) / self.total_bytes.max(1);
            println!("Compressing ZIP… {pct}%");
            self.next_progress = (self.bytes_done / PROGRESS_STEP_BYTES + 1) * PROGRESS_STEP_BYTES;
        }
    }
}

fn process_small_entry(entry: &SourceEntry, level: u32) -> Result<SmallEntryResult, ZipError> {
    let raw = fs::read(&entry.abs_path)?;
    let name_bytes = entry.rel_posix.as_bytes().to_vec();
    if name_bytes.len() > u16::MAX as usize {
        return Err(ZipError::Message(format!(
            "Entry path too long for ZIP: {}",
            entry.rel_posix
        )));
    }
    let crc = crc32fast::hash(&raw);
    if should_store_uncompressed(&entry.abs_path, raw.len() as u64, level) {
        return Ok(SmallEntryResult {
            name_bytes,
            method: METHOD_STORED,
            crc,
            payload: raw,
        });
    }
    let (compressed, _) = compress_raw_deflate_chunk(&raw, level, true)?;
    if !raw.is_empty() && compressed.len() >= raw.len() {
        return Ok(SmallEntryResult {
            name_bytes,
            method: METHOD_STORED,
            crc,
            payload: raw,
        });
    }
    Ok(SmallEntryResult {
        name_bytes,
        method: METHOD_DEFLATED,
        crc,
        payload: compressed,
    })
}

fn write_large_entry<W: Write + Seek>(
    writer: &mut BufWriter<W>,
    entry: &SourceEntry,
    level: u32,
    batch_chunks: usize,
    progress: &mut ProgressState<'_>,
) -> Result<CentralDirRecord, ZipError> {
    let name_bytes = entry.rel_posix.as_bytes().to_vec();
    if name_bytes.len() > u16::MAX as usize {
        return Err(ZipError::Message(format!(
            "Entry path too long for ZIP: {}",
            entry.rel_posix
        )));
    }
    let flags = if entry.rel_posix.is_ascii() {
        0
    } else {
        FLAG_UTF8
    };
    let store_only = should_store_uncompressed(&entry.abs_path, entry.size, level);
    let method = if store_only {
        METHOD_STORED
    } else {
        METHOD_DEFLATED
    };
    let zip64 = entry.size >= LFH_ZIP64_THRESHOLD;
    let local_header_offset = writer.stream_position()?;

    // Write placeholder local header (no DATA_DESCRIPTOR_FLAG so linear readers work).
    let placeholder = build_local_header(&LocalHeader {
        name_bytes: &name_bytes,
        flags,
        method,
        dos_time: entry.dos_time,
        dos_date: entry.dos_date,
        crc32: 0,
        compressed_size: 0,
        uncompressed_size: entry.size,
        zip64,
    });
    writer.write_all(&placeholder)?;

    let mut file = BufReader::with_capacity(IO_BUF_SIZE, File::open(&entry.abs_path)?);
    let mut remaining = entry.size;
    let mut combined_crc = 0u32;
    let mut compressed_total = 0u64;

    if store_only {
        let mut buf = vec![0u8; IO_BUF_SIZE];
        let mut hasher = crc32fast::Hasher::new();
        while remaining > 0 {
            progress.check_cancel()?;
            let to_read = remaining.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..to_read])?;
            hasher.update(&buf[..to_read]);
            writer.write_all(&buf[..to_read])?;
            remaining -= to_read as u64;
            compressed_total += to_read as u64;
            progress.advance(to_read as u64);
        }
        combined_crc = hasher.finalize();
    } else {
        while remaining > 0 {
            progress.check_cancel()?;
            let mut batch: Vec<(Vec<u8>, bool)> = Vec::with_capacity(batch_chunks);
            for _ in 0..batch_chunks {
                if remaining == 0 {
                    break;
                }
                let to_read = remaining.min(CHUNK_SIZE as u64) as usize;
                let mut chunk = vec![0u8; to_read];
                file.read_exact(&mut chunk)?;
                remaining -= to_read as u64;
                let is_last = remaining == 0;
                batch.push((chunk, is_last));
            }

            let cancelled_flag = progress.cancelled_flag;
            let results: Vec<Result<ChunkResult, ZipError>> = batch
                .into_par_iter()
                .map(|(chunk, is_last)| {
                    if cancelled_flag.load(Ordering::Relaxed) {
                        return Err(ZipError::Cancelled);
                    }
                    let raw_len = chunk.len();
                    let (compressed, crc) = compress_raw_deflate_chunk(&chunk, level, is_last)?;
                    Ok(ChunkResult {
                        compressed,
                        crc,
                        raw_len,
                    })
                })
                .collect();

            for item in results {
                let chunk_res = item?;
                writer.write_all(&chunk_res.compressed)?;
                combined_crc = crc32_combine(combined_crc, chunk_res.crc, chunk_res.raw_len as u64);
                compressed_total += chunk_res.compressed.len() as u64;
                progress.advance(chunk_res.raw_len as u64);
            }
        }
    }

    let end_pos = writer.stream_position()?;
    let patched = build_local_header(&LocalHeader {
        name_bytes: &name_bytes,
        flags,
        method,
        dos_time: entry.dos_time,
        dos_date: entry.dos_date,
        crc32: combined_crc,
        compressed_size: compressed_total,
        uncompressed_size: entry.size,
        zip64,
    });
    writer.seek(SeekFrom::Start(local_header_offset))?;
    writer.write_all(&patched)?;
    writer.seek(SeekFrom::Start(end_pos))?;

    Ok(CentralDirRecord {
        name_bytes,
        flags,
        method,
        dos_time: entry.dos_time,
        dos_date: entry.dos_date,
        crc32: combined_crc,
        compressed_size: compressed_total,
        uncompressed_size: entry.size,
        external_attr: entry.external_attr,
        local_header_offset,
    })
}

fn compute_sha256(
    file: &mut File,
    cancel_file: Option<&Path>,
    cancelled_flag: &AtomicBool,
) -> Result<String, ZipError> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_BUF_SIZE];
    loop {
        check_cancel(cancel_file, cancelled_flag)?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn partial_path_for(dest_zip: &Path) -> PathBuf {
    let mut name = dest_zip
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".part");
    dest_zip.with_file_name(name)
}

fn sha256_path_for(dest_zip: &Path) -> PathBuf {
    let mut name = dest_zip
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(".sha256");
    dest_zip.with_file_name(name)
}

fn run(cfg: &Config) -> Result<(), ZipError> {
    let cancelled_flag = AtomicBool::new(false);
    let cancel_file = cfg.cancel_file.as_deref();
    check_cancel(cancel_file, &cancelled_flag)?;

    if !cfg.source_dir.is_dir() {
        return Err(ZipError::Message(format!(
            "Source directory does not exist: {}",
            cfg.source_dir.display()
        )));
    }

    if cfg.threads > 0 {
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(cfg.threads)
            .build_global();
    }
    let worker_threads = rayon::current_num_threads().max(1);
    let batch_chunks = worker_threads.clamp(2, 32);

    let entries = collect_entries(&cfg.source_dir)?;
    let total_bytes: u64 = entries.iter().map(|e| e.size).sum();

    if let Some(parent) = cfg.dest_zip.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let partial = partial_path_for(&cfg.dest_zip);
    let _ = fs::remove_file(&partial);

    let write_res: Result<Option<String>, ZipError> = (|| {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&partial)?;
        let mut writer = BufWriter::with_capacity(IO_BUF_SIZE, file);
        let mut cd_records = Vec::with_capacity(entries.len());
        let mut progress = ProgressState {
            cancel_file,
            cancelled_flag: &cancelled_flag,
            bytes_done: 0,
            next_progress: PROGRESS_STEP_BYTES,
            total_bytes,
        };

        let mut i = 0;
        while i < entries.len() {
            progress.check_cancel()?;

            if entries[i].size > SMALL_FILE_LIMIT {
                let rec = write_large_entry(
                    &mut writer,
                    &entries[i],
                    cfg.level,
                    batch_chunks,
                    &mut progress,
                )?;
                cd_records.push(rec);
                i += 1;
                continue;
            }

            // Group consecutive small files into a bounded parallel batch.
            let batch_start = i;
            let mut batch_bytes = 0u64;
            while i < entries.len()
                && entries[i].size <= SMALL_FILE_LIMIT
                && (batch_bytes == 0 || batch_bytes + entries[i].size <= SMALL_BATCH_BYTES)
            {
                batch_bytes += entries[i].size;
                i += 1;
            }
            let slice = &entries[batch_start..i];
            let compressed_batch: Vec<Result<SmallEntryResult, ZipError>> = slice
                .par_iter()
                .map(|entry| {
                    if cancelled_flag.load(Ordering::Relaxed) {
                        return Err(ZipError::Cancelled);
                    }
                    process_small_entry(entry, cfg.level)
                })
                .collect();

            for (entry, res) in slice.iter().zip(compressed_batch) {
                let small = res?;
                let flags = if entry.rel_posix.is_ascii() {
                    0
                } else {
                    FLAG_UTF8
                };
                let local_header_offset = writer.stream_position()?;
                let header = build_local_header(&LocalHeader {
                    name_bytes: &small.name_bytes,
                    flags,
                    method: small.method,
                    dos_time: entry.dos_time,
                    dos_date: entry.dos_date,
                    crc32: small.crc,
                    compressed_size: small.payload.len() as u64,
                    uncompressed_size: entry.size,
                    zip64: false,
                });
                writer.write_all(&header)?;
                writer.write_all(&small.payload)?;
                cd_records.push(CentralDirRecord {
                    name_bytes: small.name_bytes,
                    flags,
                    method: small.method,
                    dos_time: entry.dos_time,
                    dos_date: entry.dos_date,
                    crc32: small.crc,
                    compressed_size: small.payload.len() as u64,
                    uncompressed_size: entry.size,
                    external_attr: entry.external_attr,
                    local_header_offset,
                });
                progress.advance(entry.size);
            }
        }

        let cd_offset = writer.stream_position()?;
        write_central_directory_and_eocd(&mut writer, &cd_records, cd_offset)?;
        writer.flush()?;

        let mut file = writer
            .into_inner()
            .map_err(|e| ZipError::Io(e.into_error()))?;
        file.sync_data()?;

        if cfg.write_sha256 {
            if total_bytes >= PROGRESS_STEP_BYTES {
                println!("Calculating ZIP SHA-256…");
            }
            let hex = compute_sha256(&mut file, cancel_file, &cancelled_flag)?;
            Ok(Some(hex))
        } else {
            Ok(None)
        }
    })();

    let maybe_sha = match write_res {
        Ok(res) => res,
        Err(err) => {
            let _ = fs::remove_file(&partial);
            return Err(err);
        }
    };

    check_cancel(cancel_file, &cancelled_flag).inspect_err(|_| {
        let _ = fs::remove_file(&partial);
    })?;

    if cfg.dest_zip.exists() {
        let _ = fs::remove_file(&cfg.dest_zip);
    }
    fs::rename(&partial, &cfg.dest_zip)?;

    if let Some(hex) = maybe_sha {
        let dest_name = cfg
            .dest_zip
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("package.zip"));
        let sha_path = sha256_path_for(&cfg.dest_zip);
        fs::write(&sha_path, format!("{hex}  {dest_name}\n"))?;
    }

    Ok(())
}

fn main() {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            process::exit(2);
        }
    };

    match run(&cfg) {
        Ok(()) => {}
        Err(ZipError::Cancelled) => {
            eprintln!("Task cancelled.");
            process::exit(130);
        }
        Err(ZipError::Io(err)) => {
            eprintln!("fastzip I/O error: {err}");
            process::exit(1);
        }
        Err(ZipError::Message(msg)) => {
            eprintln!("fastzip error: {msg}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;

    #[test]
    fn crc32_combine_matches_contiguous_hash() {
        let mut data = Vec::with_capacity(4_500_000);
        for i in 0..4_500_000usize {
            data.push(((i * 31 + 7) & 0xff) as u8);
        }
        for split in [0, 1, 7, 1024, CHUNK_SIZE, CHUNK_SIZE + 123, data.len()] {
            let (left, right) = data.split_at(split);
            let crc_l = crc32fast::hash(left);
            let crc_r = crc32fast::hash(right);
            let combined = crc32_combine(crc_l, crc_r, right.len() as u64);
            assert_eq!(combined, crc32fast::hash(&data), "split={split}");
        }
    }

    #[test]
    fn chunked_sync_flush_deflate_roundtrips_cleanly() {
        let mut data = Vec::with_capacity(CHUNK_SIZE * 2 + 17_321);
        for i in 0..(CHUNK_SIZE * 2 + 17_321) {
            // Mix compressible and pseudo-random bytes.
            data.push(if (i / 4096) % 2 == 0 {
                b'A'
            } else {
                ((i.wrapping_mul(1_103_515_245).wrapping_add(12_345)) >> 16) as u8
            });
        }

        let chunks: Vec<&[u8]> = data.chunks(CHUNK_SIZE).collect();
        let mut stream = Vec::new();
        let mut combined_crc = 0u32;
        for (idx, chunk) in chunks.iter().enumerate() {
            let is_last = idx + 1 == chunks.len();
            let (comp, crc) = compress_raw_deflate_chunk(chunk, 3, is_last).unwrap();
            stream.extend_from_slice(&comp);
            combined_crc = crc32_combine(combined_crc, crc, chunk.len() as u64);
        }

        assert_eq!(combined_crc, crc32fast::hash(&data));

        let mut decoded = Vec::new();
        DeflateDecoder::new(&stream[..])
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn dos_timestamp_epoch_and_modern_date() {
        assert_eq!(system_time_to_dos(UNIX_EPOCH), (0, 0x0021));
        // 2026-12-07 00:00:00 UTC -> year 2026 (46), month 12, day 7
        let secs = 1_796_601_600u64;
        let (t, d) = system_time_to_dos(UNIX_EPOCH + std::time::Duration::from_secs(secs));
        assert_eq!(t, 0);
        assert_eq!((d >> 9) + 1980, 2026);
        assert_eq!((d >> 5) & 0xf, 12);
        assert_eq!(d & 0x1f, 7);
    }
}
