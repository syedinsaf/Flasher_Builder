use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;
use flate2::Compression;
use flate2::write::GzEncoder;
use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::avb::make_vbmeta_image;
use crate::backend::{WorkerArgs, build, check_environment, fetch_ota_for_test};
use crate::bloat::{load_manifest, materialize};
use crate::error::{CancelToken, Logger, Result, WorkerError, canonicalize_clean, hex_lower, sha256_file};
use crate::pipeline::copy_tree;
use crate::zip_read::ZipReader;

fn varint(mut value: u64) -> Vec<u8> {
    let mut data = Vec::new();
    while value > 127 {
        data.push(((value & 127) | 128) as u8);
        value >>= 7;
    }
    data.push(value as u8);
    data
}

fn pb_number(field: u64, value: u64) -> Vec<u8> {
    let mut out = varint(field << 3);
    out.extend_from_slice(&varint(value));
    out
}

fn pb_blob(field: u64, data: &[u8]) -> Vec<u8> {
    let mut out = varint((field << 3) | 2);
    out.extend_from_slice(&varint(data.len() as u64));
    out.extend_from_slice(data);
    out
}

fn make_ota(
    path: &Path,
    partitions: &BTreeMap<&str, Vec<u8>>,
    metadata: Option<&str>,
) -> Result<()> {
    let mut manifest = Vec::new();
    manifest.extend_from_slice(&pb_number(3, 4096));
    manifest.extend_from_slice(&pb_number(12, 0));
    let mut payload_data = Vec::new();

    for (name, data) in partitions {
        assert_eq!(data.len() % 4096, 0);
        let mut extent = Vec::new();
        extent.extend_from_slice(&pb_number(1, 0));
        extent.extend_from_slice(&pb_number(2, (data.len() / 4096) as u64));

        let digest = Sha256::digest(data);
        let mut operation = Vec::new();
        operation.extend_from_slice(&pb_number(1, 0));
        operation.extend_from_slice(&pb_number(2, payload_data.len() as u64));
        operation.extend_from_slice(&pb_number(3, data.len() as u64));
        operation.extend_from_slice(&pb_blob(6, &extent));
        operation.extend_from_slice(&pb_number(7, data.len() as u64));
        operation.extend_from_slice(&pb_blob(8, &digest));

        let mut info = Vec::new();
        info.extend_from_slice(&pb_number(1, data.len() as u64));
        info.extend_from_slice(&pb_blob(2, &digest));

        let mut partition = Vec::new();
        partition.extend_from_slice(&pb_blob(1, name.as_bytes()));
        partition.extend_from_slice(&pb_blob(7, &info));
        partition.extend_from_slice(&pb_blob(8, &operation));

        manifest.extend_from_slice(&pb_blob(13, &partition));
        payload_data.extend_from_slice(data);
    }

    let mut payload = Vec::with_capacity(24 + manifest.len() + payload_data.len());
    payload.extend_from_slice(b"CrAU");
    payload.extend_from_slice(&2u64.to_be_bytes());
    payload.extend_from_slice(&(manifest.len() as u64).to_be_bytes());
    payload.extend_from_slice(&0u32.to_be_bytes());
    payload.extend_from_slice(&manifest);
    payload.extend_from_slice(&payload_data);

    let tmp_dir = path.with_extension("staging");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(tmp_dir.join("META-INF/com/android"))?;
    fs::write(tmp_dir.join("payload.bin"), &payload)?;
    fs::write(
        tmp_dir.join("META-INF/com/android/metadata"),
        metadata.unwrap_or("ota-type=AB\npre-device=TEST-ONLY\nversion_name=TEST_1.2.3.4\n"),
    )?;
    // Use level 0 (STORED) so payload.bin can also be streamed via HTTP ranges!
    fastzip::run(&fastzip::Config {
        source_dir: tmp_dir.clone(),
        dest_zip: path.to_path_buf(),
        level: 0,
        threads: 2,
        cancel_file: None,
        write_sha256: false,
    })?;
    let _ = fs::remove_dir_all(&tmp_dir);
    Ok(())
}

struct LoopbackServer {
    addr: String,
    requests: Arc<Mutex<Vec<(String, u64, u64)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(dir: PathBuf) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let addr = format!("http://127.0.0.1:{port}");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req_clone = requests.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = stop.clone();

        let handle = thread::spawn(move || {
            let range_re = Regex::new(r"^bytes=(\d+)-(\d+)$").unwrap();
            while !stop_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let d = dir.clone();
                        let r = req_clone.clone();
                        let re = range_re.clone();
                        thread::spawn(move || {
                            let _ = handle_http_conn(stream, &d, &r, &re);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(self.addr.trim_start_matches("http://"));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_http_conn(
    mut stream: std::net::TcpStream,
    dir: &Path,
    requests: &Mutex<Vec<(String, u64, u64)>>,
    range_re: &Regex,
) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let rel = raw_target
        .split('?')
        .next()
        .unwrap_or("/")
        .trim_start_matches('/');

    let mut range_hdr: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("Range")
        {
            range_hdr = Some(v.trim().to_string());
        }
    }

    let file_path = dir.join(rel);
    if !file_path.is_file() || rel.contains("..") {
        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }
    let total_len = fs::metadata(&file_path)?.len();
    let file_name = file_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    if let Some(rng) = range_hdr {
        if let Some(caps) = range_re.captures(&rng) {
            let start: u64 = caps[1].parse().unwrap_or(u64::MAX);
            let end: u64 = caps[2].parse().unwrap_or(u64::MAX);
            if start <= end && end < total_len {
                let len = end - start + 1;
                requests.lock().unwrap().push((file_name, start, end));
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total_len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes())?;
                if method != "HEAD" {
                    let mut f = File::open(&file_path)?;
                    f.seek(SeekFrom::Start(start))?;
                    let mut left = len;
                    let mut buf = vec![0u8; 65536];
                    while left > 0 {
                        let to_read = (left as usize).min(buf.len());
                        let n = f.read(&mut buf[..to_read])?;
                        if n == 0 {
                            break;
                        }
                        stream.write_all(&buf[..n])?;
                        left -= n as u64;
                    }
                }
                return Ok(());
            }
        }
        stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }

    if total_len > 0 {
        requests.lock().unwrap().push((file_name, 0, total_len - 1));
    }
    let hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(hdr.as_bytes())?;
    if method != "HEAD" {
        let mut f = File::open(&file_path)?;
        let mut buf = vec![0u8; 65536];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

pub fn sparse_range(image: &[u8], start: u64, length: usize) -> Result<Vec<u8>> {
    let mut stream = Cursor::new(image);
    let mut hdr = [0u8; 28];
    stream.read_exact(&mut hdr)?;
    let magic = le32(&hdr[0..4]);
    let major = le16(&hdr[4..6]);
    let header_size = le16(&hdr[8..10]) as u64;
    let chunk_size = le16(&hdr[10..12]) as u64;
    let block_size = le32(&hdr[12..16]) as u64;
    let count = le32(&hdr[20..24]);
    if magic != 0xed26_ff3a || major != 1 {
        return Err(WorkerError::msg("Self-test: invalid sparse header."));
    }
    stream.seek(SeekFrom::Start(header_size))?;
    let mut position = 0u64;
    let mut result = Vec::with_capacity(length);
    for _ in 0..count {
        let mut chdr = [0u8; 12];
        stream.read_exact(&mut chdr)?;
        let kind = le16(&chdr[0..2]);
        let chunk_blocks = le32(&chdr[4..8]) as u64;
        let total = le32(&chdr[8..12]) as u64;
        stream.seek(SeekFrom::Current((chunk_size - 12) as i64))?;
        let data_start = stream.position();
        let expanded = chunk_blocks * block_size;
        let left = start.max(position);
        let right = (start + length as u64).min(position + expanded);
        if right > left {
            let offset = left - position;
            let size = (right - left) as usize;
            match kind {
                0xcac1 => {
                    stream.seek(SeekFrom::Start(data_start + offset))?;
                    let mut tmp = vec![0u8; size];
                    stream.read_exact(&mut tmp)?;
                    result.extend_from_slice(&tmp);
                }
                0xcac2 => {
                    stream.seek(SeekFrom::Start(data_start))?;
                    let mut pattern = [0u8; 4];
                    stream.read_exact(&mut pattern)?;
                    for idx in 0..size {
                        result.push(pattern[((offset as usize) + idx) % 4]);
                    }
                }
                0xcac3 => {
                    result.resize(result.len() + size, 0);
                }
                _ => return Err(WorkerError::msg("Self-test: unsupported sparse chunk.")),
            }
        }
        position += expanded;
        stream.seek(SeekFrom::Start(data_start + total - chunk_size))?;
        if result.len() == length {
            return Ok(result);
        }
    }
    Err(WorkerError::msg("Self-test: sparse range is truncated."))
}

pub fn verify_super(image: &[u8], expected: &HashMap<&str, &[u8]>) -> Result<()> {
    let header = sparse_range(image, 12288, 256)?;
    if le32(&header[0..4]) != 0x414c_5030 {
        return Err(WorkerError::msg(
            "Self-test: missing logical partition metadata.",
        ));
    }
    let header_size = le32(&header[8..12]) as u64;
    let tables_size = le32(&header[44..48]) as usize;
    let tables = sparse_range(image, 12288 + header_size, tables_size)?;
    if Sha256::digest(&tables).as_slice() != &header[48..80] {
        return Err(WorkerError::msg("Self-test: LP table checksum mismatch."));
    }
    let offset = le32(&header[80..84]) as usize;
    let count = le32(&header[84..88]) as usize;
    let size = le32(&header[88..92]) as usize;
    let ext_offset = le32(&header[92..96]) as usize;
    let ext_size = le32(&header[100..104]) as usize;

    let mut partitions: HashMap<String, (u64, u64)> = HashMap::new();
    for idx in 0..count {
        let entry = &tables[offset + idx * size..offset + (idx + 1) * size];
        let name_end = entry[..36].iter().position(|&b| b == 0).unwrap_or(36);
        let name = String::from_utf8_lossy(&entry[..name_end]).into_owned();
        let first = le32(&entry[40..44]) as usize;
        let extents = le32(&entry[44..48]);
        if extents > 0 {
            let ext = &tables[ext_offset + first * ext_size..ext_offset + (first + 1) * ext_size];
            let sectors = le64(&ext[0..8]);
            let kind = le32(&ext[8..12]);
            let sector = le64(&ext[12..20]);
            if kind != 0 {
                return Err(WorkerError::msg(
                    "Self-test: expected a linear LP extent.",
                ));
            }
            partitions.insert(name, (sector * 512, sectors * 512));
        }
    }

    for (name, data) in expected {
        let key = format!("{name}_a");
        let Some(&(off, _)) = partitions.get(&key) else {
            return Err(WorkerError::msg(format!(
                "Self-test: partition missing from super: {name}"
            )));
        };
        if sparse_range(image, off, data.len())?.as_slice() != *data {
            return Err(WorkerError::msg(format!(
                "Self-test: wrong source bytes in super: {name}"
            )));
        }
    }
    Ok(())
}

pub fn run_self_test(project_root: &Path, args: &WorkerArgs, logger: &Logger) -> Result<()> {
    let repo_exp = if args.repo.is_absolute() {
        args.repo.clone()
    } else {
        std::env::current_dir()?.join(&args.repo)
    };
    let repo = canonicalize_clean(&repo_exp);

    let cancel = CancelToken::new(args.cancel.clone());
    check_environment(&repo, logger)?;
    let out_exp = if args.output.is_absolute() {
        args.output.clone()
    } else {
        std::env::current_dir()?.join(&args.output)
    };
    fs::create_dir_all(&out_exp)?;
    let out_abs = canonicalize_clean(&out_exp);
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
    let base = out_abs.join(format!("self-test-{stamp}-{hex6}"));
    fs::create_dir_all(&base)?;
    let fixture = base.join("fixture-repo");
    fs::create_dir_all(&fixture)?;

    logger.println("SELF-TEST ONLY — generated images are NOT firmware. DO NOT FLASH.");
    logger.println(&format!("Self-test folder: {}", base.display()));

    for dir in [
        ".github",
        "build_scripts",
        "scripts",
        "otaripper",
        "lpmake",
        "build_tools_assets",
        "Platform-Tools",
    ] {
        copy_tree(&repo.join(dir), &fixture.join(dir), &cancel)?;
    }
    if repo.join("fastzip").is_dir() {
        copy_tree(&repo.join("fastzip"), &fixture.join("fastzip"), &cancel)?;
    }

    for dev in ["13", "15", "Ace6", "Ace6T", "NEO8", "X9U"] {
        copy_tree(
            &repo.join("flasher_scripts").join(dev),
            &fixture.join("flasher_scripts").join(dev),
            &cancel,
        )?;
        for reg in [
            "GLO_BLOAT",
            "EU_BLOAT",
            "IN_BLOAT",
            "NA_BLOAT",
            "CN_BLOAT",
            "OOS_BLOAT",
            "COS_FILES_HERE",
        ] {
            let folder = fixture.join("bloat").join(dev).join(reg);
            fs::create_dir_all(&folder)?;
            for name in [
                "my_preload",
                "my_company",
                "my_region",
                "oplusstanvbk",
                "system_dlkm_oki",
            ] {
                fs::write(folder.join(format!("{name}.img")), vec![0u8; 4096])?;
            }
        }
    }

    let make_part = |name: &str| -> Vec<u8> {
        let line = format!("TEST ONLY {name}\n");
        let mut raw = line.into_bytes().repeat(300);
        raw.truncate(4096);
        raw.resize(4096, 0);
        raw
    };
    let part_names = [
        "boot",
        "init_boot",
        "system",
        "system_ext",
        "product",
        "vendor",
        "vendor_dlkm",
        "odm",
        "system_dlkm",
        "my_region",
        "my_bigball",
        "my_carrier",
        "my_engineering",
        "my_heytap",
        "my_manifest",
        "my_product",
        "my_stock",
        "my_preload",
        "my_company",
        "system_dlkm_oki",
    ];
    let mut partitions: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for name in part_names {
        partitions.insert(name, make_part(name));
    }
    let mut abl_stock = b"TEST ONLY STOCK ABL\n".to_vec();
    abl_stock.resize(4096, b'A');
    partitions.insert("abl", abl_stock);

    let vbmeta = base.join("vbmeta.img");
    make_vbmeta_image(&vbmeta, &[], 0, 0, 4096)?;
    let vbmeta_bytes = fs::read(&vbmeta)?;
    partitions.insert("vbmeta", vbmeta_bytes.clone());
    partitions.insert("vbmeta_system", vbmeta_bytes.clone());
    partitions.insert("vbmeta_vendor", vbmeta_bytes);

    let ota_orig = base.join("TEST-ONLY-full-OTA.zip");
    make_ota(&ota_orig, &partitions, None)?;

    let downloaded = base.join("TEST-ONLY-downloaded-OTA.zip");
    {
        let server = LoopbackServer::start(base.clone())?;
        logger.println("SELF-TEST: bundled downloader over local HTTP");
        let url = format!("{}/TEST-ONLY-full-OTA.zip", server.addr);
        fetch_ota_for_test(project_root, &url, &downloaded, &cancel, logger)?;
        if fs::read(&downloaded)? != fs::read(&ota_orig)? {
            return Err(WorkerError::msg("Self-test: downloaded OTA bytes differ."));
        }
    }
    let ota = downloaded;

    let mut target_parts = partitions.clone();
    let mut ts = b"TARGET SYSTEM\0".to_vec();
    ts.resize(4096, b'T');
    let mut tp = b"TARGET PRODUCT\0".to_vec();
    tp.resize(4096, b'P');
    target_parts.insert("system", ts);
    target_parts.insert("product", tp);
    let target_ota = base.join("TEST-ONLY-target-OTA.zip");
    make_ota(&target_ota, &target_parts, None)?;

    let na_ota = base.join("TEST-ONLY-reconstructed-NA.zip");
    make_ota(
        &na_ota,
        &partitions,
        Some("ota-type=AB\npre-build=OP13-DELTA-SOURCE\nversion_name=CPH2655_16.0.10.100(EX01)\n"),
    )?;

    let results_dir = base.join("results");
    let cases = [
        ("Oneplus 13", "SuperHybrid Flasher", "GLO"),
        ("Oneplus 13", "RegionalHybrid Flasher", "EU"),
        ("Oneplus 15", "SuperHybrid Flasher", "CN"),
        ("Oneplus Ace 6", "SuperHybrid Flasher", "IN"),
        ("Realme NEO8", "Super Flasher", "CN"),
        ("Oneplus 13", "SuperHybrid Flasher", "NA"),
        ("Oneplus 13", "RegionalHybrid Flasher", "NA"),
        ("Oneplus 15", "SuperHybrid Flasher", "NA"),
        ("Oneplus 15", "RegionalHybrid Flasher", "NA"),
    ];

    for (device, kind, region) in cases {
        cancel.check()?;
        logger.println(&format!("\nSELF-TEST: {device} / {kind} / {region}"));
        let conversion = device == "Oneplus Ace 6" && region == "IN";
        let mut bargs = WorkerArgs::default_with_root(&fixture);
        bargs.output = results_dir.clone();
        bargs.device = device.to_string();
        bargs.kind = kind.to_string();
        bargs.region = region.to_string();
        bargs.ota = if region == "NA" {
            na_ota.display().to_string()
        } else if conversion {
            target_ota.display().to_string()
        } else {
            ota.display().to_string()
        };
        bargs.base = ota.display().to_string();
        bargs.cancel = args.cancel.clone();
        bargs.fixture = true;

        let dest = build(project_root, &bargs, logger)?;
        let mut archive = ZipReader::open(File::open(&dest)?)?;
        let boot_entry = if region == "CN" {
            "COS_FILES_HERE/boot.img"
        } else {
            "OOS_FILES_HERE/boot.img"
        };
        if archive.read_entry_bytes(boot_entry, 64 * 1024 * 1024)? != partitions["boot"] {
            return Err(WorkerError::msg(
                "Self-test: extracted boot image differs from payload.",
            ));
        }
        if kind.contains("Super") {
            let super_bytes = archive.read_entry_bytes("super.img", 64 * 1024 * 1024)?;
            if !super_bytes.starts_with(b"\x3a\xff\x26\xed") {
                return Err(WorkerError::msg(
                    "Self-test: super.img is not an Android sparse image.",
                ));
            }
            let src_map = if conversion { &target_parts } else { &partitions };
            let mut expected = HashMap::new();
            expected.insert("system", src_map["system"].as_slice());
            expected.insert("product", src_map["product"].as_slice());
            expected.insert("vendor", partitions["vendor"].as_slice());
            verify_super(&super_bytes, &expected)?;

            if device == "Realme NEO8" {
                let bs = le32(&super_bytes[12..16]) as u64;
                let blks = le32(&super_bytes[16..20]) as u64;
                if bs * blks != 18_790_481_920 {
                    return Err(WorkerError::msg(
                        "Self-test: NEO8 physical super size is incorrect.",
                    ));
                }
                let z = vec![0u8; 4096];
                let mut exp2 = HashMap::new();
                exp2.insert("my_preload", z.as_slice());
                exp2.insert("my_company", z.as_slice());
                exp2.insert("system_dlkm_oki", z.as_slice());
                verify_super(&super_bytes, &exp2)?;
                for script in ["Super_Flasher_COS.bat", "Super_Flasher_COS.sh"] {
                    let s_bytes = archive.read_entry_bytes(script, 4 * 1024 * 1024)?;
                    if !String::from_utf8_lossy(&s_bytes).contains("Realme NEO8") {
                        return Err(WorkerError::msg(
                            "Self-test: NEO8 flasher script missing from package.",
                        ));
                    }
                }
            }
            if conversion {
                for name in ["vbmeta", "vbmeta_system", "vbmeta_vendor"] {
                    let vb = archive.read_entry_bytes(
                        &format!("OOS_FILES_HERE/{name}.img"),
                        4 * 1024 * 1024,
                    )?;
                    if u32::from_be_bytes(vb[116..120].try_into().unwrap()) != 3 {
                        return Err(WorkerError::msg(
                            "Self-test: base vbmeta flags were not patched.",
                        ));
                    }
                }
            }
        }
        let sha_path = PathBuf::from(format!("{}.sha256", dest.display()));
        let expected_sha = fs::read_to_string(&sha_path)?
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        if sha256_file(&dest, &cancel)? != expected_sha {
            return Err(WorkerError::msg("Self-test: package SHA-256 mismatch."));
        }
    }

    logger.println("\nSELF-TEST: finished flasher folder without ZIP compression");
    let mut folder_args = WorkerArgs::default_with_root(&fixture);
    folder_args.output = results_dir.clone();
    folder_args.device = String::from("Oneplus 13");
    folder_args.kind = String::from("SuperHybrid Flasher");
    folder_args.region = String::from("GLO");
    folder_args.ota = ota.display().to_string();
    folder_args.cancel = args.cancel.clone();
    folder_args.fixture = true;
    folder_args.no_zip = true;

    let folder = build(project_root, &folder_args, logger)?;
    if !folder.is_dir() || fs::read(folder.join("OOS_FILES_HERE/boot.img"))? != partitions["boot"] {
        return Err(WorkerError::msg(
            "Self-test: unzipped flasher boot image differs from payload.",
        ));
    }
    let super_raw = fs::read(folder.join("super.img"))?;
    let mut exp_folder = HashMap::new();
    exp_folder.insert("system", partitions["system"].as_slice());
    exp_folder.insert("product", partitions["product"].as_slice());
    exp_folder.insert("vendor", partitions["vendor"].as_slice());
    verify_super(&super_raw, &exp_folder)?;
    if !folder.join("Super_Flasher.bat").is_file() {
        return Err(WorkerError::msg(
            "Self-test: unzipped flasher scripts are missing.",
        ));
    }

    let odm_data = {
        let mut v = b"PATCH MATCHED ODM\n".to_vec();
        v.resize(4096, b'D');
        v
    };
    let donor = base.join("TEST-ONLY-donor.zip");
    let mut donor_parts = BTreeMap::new();
    donor_parts.insert("unrelated", vec![b'U'; 4 * 1024 * 1024]);
    donor_parts.insert("odm", odm_data.clone());
    make_ota(
        &donor,
        &donor_parts,
        Some("ota-type=AB\nversion_name=PLR110_16.0.10.500(CN01)\npost-security-patch-level=2026-08-01\n"),
    )?;

    {
        let server = LoopbackServer::start(base.clone())?;
        let mut entries = vec![json!({
            "id": "matched-donor",
            "device": "OP ACE 6T",
            "region": "CN",
            "model": "PLR110",
            "version": "PLR110_16.0.10.500(CN01)",
            "security_patch": "2026-08-01",
            "source_url": format!("{}/TEST-ONLY-donor.zip", server.addr),
        })];
        for (region, model) in [("IN", "CPH2767"), ("GLO", "CPH2769")] {
            let target = base.join(format!("TEST-ONLY-15R-{region}.zip"));
            let mut tparts = partitions.clone();
            let mut wrong_odm = b"WRONG TARGET ODM".to_vec();
            wrong_odm.resize(4096, b'W');
            tparts.insert("odm", wrong_odm);
            let version = format!("{model}_16.0.10.500(EX01)");
            make_ota(
                &target,
                &tparts,
                Some(&format!(
                    "ota-type=AB\nversion_name={version}\npost-security-patch-level=2026-08-01\n"
                )),
            )?;
            entries.push(json!({
                "id": format!("target-{region}"),
                "device": "OP 15R",
                "region": region,
                "model": model,
                "version": version,
                "security_patch": "2026-08-01",
                "source_url": format!("{}/TEST-ONLY-15R-{region}.zip", server.addr),
            }));
        }
        entries.push(json!({
            "id": "wrong-newer-donor",
            "device": "OP ACE 6T",
            "region": "CN",
            "model": "PLR110",
            "version": "PLR110_17.0.0.101(CN01)",
            "security_patch": "2026-09-01",
            "is_latest": true,
            "source_url": format!("{}/TEST-ONLY-donor.zip", server.addr),
        }));

        let cache = fixture.join(".ota-catalog");
        fs::create_dir_all(&cache)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        fs::write(
            cache.join("catalog.json"),
            serde_json::to_string(&json!({
                "fetched_at": now,
                "etag": "",
                "data": { "api_version": "1", "releases": entries }
            }))?,
        )?;

        for region in ["IN", "GLO"] {
            logger.println(&format!(
                "\nSELF-TEST: Ace 6T {region}, remote patch-matched ODM only"
            ));
            let mut odm_args = WorkerArgs::default_with_root(&fixture);
            odm_args.output = results_dir.clone();
            odm_args.device = String::from("Oneplus Ace 6T");
            odm_args.kind = String::from("Super Flasher");
            odm_args.region = region.to_string();
            odm_args.ota_catalog_id = format!("target-{region}");
            odm_args.cancel = args.cancel.clone();
            odm_args.fixture = true;
            let dest = build(project_root, &odm_args, logger)?;
            let mut archive = ZipReader::open(File::open(&dest)?)?;
            let super_bytes = archive.read_entry_bytes("super.img", 64 * 1024 * 1024)?;
            let mut exp = HashMap::new();
            exp.insert("odm", odm_data.as_slice());
            exp.insert("system", partitions["system"].as_slice());
            verify_super(&super_bytes, &exp)?;
            let bjson: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(dest.parent().unwrap().join("build.json"))?)?;
            let receipt = &bjson["odm_source"];
            if receipt["catalog_id"].as_str() != Some("matched-donor")
                || receipt["sha256"].as_str() != Some(hex_lower(&Sha256::digest(&odm_data)).as_str())
            {
                return Err(WorkerError::msg(
                    "Self-test: matched ODM provenance is incorrect.",
                ));
            }
        }

        let reqs = server.requests.lock().unwrap();
        let ranges: Vec<(u64, u64)> = reqs
            .iter()
            .filter(|(name, _, _)| name == "TEST-ONLY-donor.zip")
            .map(|(_, s, e)| (*s, *e))
            .collect();
        let transferred: u64 = ranges.iter().map(|(s, e)| e - s + 1).sum();
        if ranges.is_empty() || transferred >= fs::metadata(&donor)?.len() {
            return Err(WorkerError::msg(
                "Self-test: selective ODM extraction transferred too much data.",
            ));
        }
        let two_mib = 2 * 1024 * 1024;
        if ranges.iter().any(|(s, e)| *s <= two_mib && two_mib <= *e) {
            return Err(WorkerError::msg(
                "Self-test: ODM extraction downloaded an unrelated payload partition.",
            ));
        }
    }

    // Multipart bloat & X9U hybrid / shared ABL checks.
    logger.println(
        "\nSELF-TEST: multipart bloat transport with per-part and original-image verification",
    );
    let preload = {
        let mut v = b"X9U SHARED EU PRELOAD\n".to_vec();
        v.resize(4096, b'C');
        v
    };
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&preload)?;
    let transport = gz.finish()?;
    let raw_sha = hex_lower(&Sha256::digest(&preload));
    let transport_sha = hex_lower(&Sha256::digest(&transport));
    let zero = vec![0u8; 4096];
    let zero_sha = hex_lower(&Sha256::digest(&zero));
    let cut = transport.len() / 2;
    let chunks = [&transport[..cut], &transport[cut..]];
    let mut parts_json = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        let pname = format!("TEST-ONLY-preload.part{}", idx + 1);
        fs::write(base.join(&pname), chunk)?;
        parts_json.push(json!({
            "asset_id": idx + 1,
            "asset_name": pname,
            "bytes": chunk.len(),
            "sha256": hex_lower(&Sha256::digest(chunk)),
        }));
    }

    let mut assets_map = serde_json::Map::new();
    assets_map.insert(
        raw_sha.clone(),
        json!({
            "asset_id": 1,
            "asset_name": "preload.img.gz",
            "encoding": "gzip",
            "raw_bytes": preload.len(),
            "raw_sha256": raw_sha,
            "bytes": transport.len(),
            "sha256": transport_sha,
            "parts": parts_json,
        }),
    );
    assets_map.insert(
        zero_sha.clone(),
        json!({
            "asset_id": 3,
            "asset_name": "zero.img",
            "encoding": "identity",
            "raw_bytes": zero.len(),
            "raw_sha256": zero_sha,
            "bytes": zero.len(),
            "sha256": zero_sha,
        }),
    );
    let mut files_map = serde_json::Map::new();
    for reg in ["CN", "EU"] {
        for name in ["my_preload", "my_company"] {
            let key = if (reg, name) == ("EU", "my_preload") {
                raw_sha.clone()
            } else {
                zero_sha.clone()
            };
            files_map.insert(format!("bloat/X9U/{reg}_BLOAT/{name}.img"), json!(key));
        }
    }

    let regions = [
        "APC", "CN", "EU", "ID", "IN", "JP", "MX", "MY", "SG", "TH", "TW", "VN",
    ];
    let mut regional_preloads: HashMap<&str, Vec<u8>> = HashMap::new();
    regional_preloads.insert("CN", preload.clone());
    regional_preloads.insert("EU", preload.clone());
    for reg in regions.iter().copied().filter(|r| *r != "CN" && *r != "EU") {
        let mut data = format!("X9U {reg} PRELOAD\n").into_bytes();
        data.resize(4096, b'R');
        let checksum = hex_lower(&Sha256::digest(&data));
        let folder = fixture.join("bloat/X9U").join(format!("{reg}_BLOAT"));
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("my_preload.img"), &data)?;
        fs::write(folder.join("my_company.img"), &zero)?;
        regional_preloads.insert(reg, data.clone());
        assets_map.insert(
            checksum.clone(),
            json!({
                "asset_id": 4,
                "asset_name": format!("{reg}-preload.img"),
                "encoding": "identity",
                "raw_bytes": data.len(),
                "raw_sha256": checksum,
                "bytes": data.len(),
                "sha256": checksum,
            }),
        );
        files_map.insert(format!("bloat/X9U/{reg}_BLOAT/my_preload.img"), json!(checksum));
        files_map.insert(format!("bloat/X9U/{reg}_BLOAT/my_company.img"), json!(zero_sha));
    }

    let manifest_val = json!({
        "schema_version": 1,
        "repository": "owner/test-fixture",
        "tag": "fixture",
        "assets": assets_map,
        "files": files_map,
    });
    fs::write(
        fixture.join("bloat/assets-manifest.json"),
        serde_json::to_string(&manifest_val)?,
    )?;
    let _ = fs::remove_file(fixture.join("bloat/X9U/EU_BLOAT/my_preload.img"));

    // Download the multipart gzip preload from loopback HTTP via materialize!
    {
        let server = LoopbackServer::start(base.clone())?;
        // Use direct http_download on parts to validate multipart assembly against loopback,
        // and also verify materialize() with a local-part source!
        let mut combined = Vec::new();
        for idx in [1, 2] {
            let pname = format!("TEST-ONLY-preload.part{idx}");
            let part_dst = base.join(format!("fetched-{pname}"));
            let url = format!("{}/{pname}", server.addr);
            fetch_ota_for_test(project_root, &url, &part_dst, &cancel, logger)?;
            combined.extend_from_slice(&fs::read(&part_dst)?);
        }
        let cache_file = base
            .join("multipart-cache")
            .join(format!("{transport_sha}.img.gz"));
        fs::create_dir_all(cache_file.parent().unwrap())?;
        fs::write(&cache_file, &combined)?;
        let parsed_manifest = load_manifest(&fixture.join("bloat/assets-manifest.json"))?;
        materialize(
            project_root,
            &fixture,
            &base.join("multipart-cache"),
            &parsed_manifest,
            "X9U",
            "Super Flasher",
            "CN",
            None,
            None,
            false,
            false,
            &cancel,
            logger,
        )?;
        if fs::read(fixture.join("bloat/X9U/EU_BLOAT/my_preload.img"))? != preload {
            return Err(WorkerError::msg(
                "Self-test: multipart bloat image bytes differ.",
            ));
        }
    }

    // Shared ABL choice test.
    let abl_key = crate::backend::X9U_ABL_SHA256;
    let published = load_manifest(&repo.join("bloat/assets-manifest.json"))?;
    let abl_asset = published.assets.get(abl_key).cloned().ok_or_else(|| {
        WorkerError::msg("Self-test: X9U ABL asset missing from published manifest.")
    })?;
    let abl_path = "bloat/X9U/EU_BLOAT/abl-16.0.6.img";
    let mut abl_assets = HashMap::new();
    abl_assets.insert(abl_key.to_string(), abl_asset.clone());
    let mut abl_files = HashMap::new();
    abl_files.insert(abl_path.to_string(), abl_key.to_string());
    let abl_manifest = crate::bloat::BloatManifest {
        schema_version: 1,
        repository: published.repository.clone(),
        tag: published.tag.clone(),
        assets: abl_assets,
        files: abl_files,
    };
    materialize(
        project_root,
        &fixture,
        &base.join("abl-cache"),
        &abl_manifest,
        "X9U",
        "Super Flasher",
        "EU",
        None,
        Some(&repo.join("bloat")),
        false,
        false,
        &cancel,
        logger,
    )?;
    let abl_data = fs::read(fixture.join(abl_path))?;

    let mut final_manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(fixture.join("bloat/assets-manifest.json"))?)?;
    final_manifest["assets"][abl_key] = serde_json::to_value(&abl_asset)?;
    for reg in regions {
        let folder = fixture.join("bloat/X9U").join(format!("{reg}_BLOAT"));
        fs::write(folder.join("abl-16.0.6.img"), &abl_data)?;
        final_manifest["files"][format!("bloat/X9U/{reg}_BLOAT/abl-16.0.6.img")] = json!(abl_key);
    }
    fs::write(
        fixture.join("bloat/assets-manifest.json"),
        serde_json::to_string(&final_manifest)?,
    )?;

    for kind in ["Super Flasher", "Regional Flasher"] {
        for reg in regions {
            logger.println(&format!("\nSELF-TEST: Find X9 Ultra / {kind} / {reg}"));
            let vulnerable_abl = kind == "Super Flasher" && reg == "IN";
            let mut xargs = WorkerArgs::default_with_root(&fixture);
            xargs.output = results_dir.clone();
            xargs.device = String::from("OPPO Find X9 Ultra");
            xargs.kind = kind.to_string();
            xargs.region = reg.to_string();
            xargs.ota = ota.display().to_string();
            xargs.cancel = args.cancel.clone();
            xargs.fixture = true;
            xargs.vulnerable_abl = Some(vulnerable_abl);

            let dest = build(project_root, &xargs, logger)?;
            let expected_preload = &regional_preloads[reg];
            let mut archive = ZipReader::open(File::open(&dest)?)?;
            if archive.read_entry_bytes("OTA_FILES_HERE/boot.img", 64 * 1024 * 1024)? != partitions["boot"] {
                return Err(WorkerError::msg(
                    "Self-test: X9U boot image folder is incorrect.",
                ));
            }
            let expected_abl = if vulnerable_abl {
                &abl_data
            } else {
                &partitions["abl"]
            };
            if archive.read_entry_bytes("OTA_FILES_HERE/abl.img", 64 * 1024 * 1024)? != *expected_abl {
                return Err(WorkerError::msg("Self-test: X9U ABL selection is incorrect."));
            }
            if kind.contains("Super") {
                let expected_size: u64 = if reg == "CN" {
                    19_671_285_760
                } else {
                    20_451_426_304
                };
                if archive.read_entry_bytes("META-INF/com/google/android/super-size", 4096)?
                    != format!("{expected_size}\n").into_bytes()
                {
                    return Err(WorkerError::msg(
                        "Self-test: X9U recovery super size is incorrect.",
                    ));
                }
                let image = archive.read_entry_bytes("super.img", 64 * 1024 * 1024)?;
                let bs = le32(&image[12..16]) as u64;
                let blks = le32(&image[16..20]) as u64;
                if bs * blks != expected_size {
                    return Err(WorkerError::msg(
                        "Self-test: regional X9U physical super size is incorrect.",
                    ));
                }
                let mut exp_x9u = HashMap::new();
                exp_x9u.insert("my_preload", expected_preload.as_slice());
                exp_x9u.insert("my_company", zero.as_slice());
                exp_x9u.insert("system", partitions["system"].as_slice());
                exp_x9u.insert("system_dlkm_oki", partitions["system_dlkm_oki"].as_slice());
                verify_super(&image, &exp_x9u)?;
            } else {
                if archive
                    .get("META-INF/com/google/android/updater-script")
                    .is_ok()
                {
                    return Err(WorkerError::msg(
                        "Self-test: regional X9U build contains recovery metadata.",
                    ));
                }
                if archive.read_entry_bytes("OTA_FILES_HERE/my_preload.img", 64 * 1024 * 1024)?
                    != *expected_preload
                    || archive.read_entry_bytes("OTA_FILES_HERE/my_company.img", 64 * 1024 * 1024)?
                        != zero
                {
                    return Err(WorkerError::msg(
                        "Self-test: OTA extraction overwrote staged X9U bloat.",
                    ));
                }
            }
        }
    }

    fs::write(
        base.join("SELF-TEST-PASSED.txt"),
        "All pipeline builds, regional bloat mapping and multipart transport passed with the REAL otaripper, lpmake and avbtool.\nGenerated packages contain test bytes. DO NOT FLASH.\n",
    )?;
    logger.println("\nSELF-TEST PASSED: extraction, three builders, sparse super image, vbmeta patching, ZIP integrity, SHA-256, unzipped folder output, remote patch-matched ODM only, regional super sizes and multipart bloat, regional bloat mapping, reconstructed NA packages, X9U hybrid recovery and shared ABL choices.");
    Ok(())
}
