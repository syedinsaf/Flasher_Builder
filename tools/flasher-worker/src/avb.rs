use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::{Result, WorkerError};

const AVB_MAGIC: &[u8; 4] = b"AVB0";
const AVB_FOOTER_MAGIC: &[u8; 4] = b"AVBf";
const AVB_HEADER_SIZE: usize = 256;
const AVB_FOOTER_SIZE: usize = 64;
const AVB_VERSION_MAJOR: u32 = 1;
const AVB_RELEASE_STRING: &[u8] = b"avbtool 1.3.0";

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn round_to_multiple(n: usize, mult: usize) -> usize {
    if mult == 0 {
        return n;
    }
    n.div_ceil(mult) * mult
}

struct ParsedImage {
    required_minor: u32,
    descriptors: Vec<(u64, Vec<u8>)>,
}

fn parse_vbmeta_image(path: &Path) -> Result<ParsedImage> {
    let mut file = File::open(path)?;
    let image_size = file.seek(SeekFrom::End(0))?;
    let mut vbmeta_offset = 0u64;

    if image_size >= AVB_FOOTER_SIZE as u64 {
        file.seek(SeekFrom::Start(image_size - AVB_FOOTER_SIZE as u64))?;
        let mut footer = [0u8; AVB_FOOTER_SIZE];
        file.read_exact(&mut footer)?;
        if &footer[0..4] == AVB_FOOTER_MAGIC {
            vbmeta_offset = be64(&footer[20..28]);
        }
    }

    file.seek(SeekFrom::Start(vbmeta_offset))?;
    let mut hdr = [0u8; AVB_HEADER_SIZE];
    file.read_exact(&mut hdr)?;
    if &hdr[0..4] != AVB_MAGIC {
        return Err(WorkerError::msg(
            "Given image does not look like a vbmeta image.",
        ));
    }

    let required_minor = be32(&hdr[8..12]);
    let auth_block_size = be64(&hdr[12..20]);
    let descriptors_offset = be64(&hdr[92..100]);
    let descriptors_size = be64(&hdr[100..108]);

    let desc_start = vbmeta_offset
        + AVB_HEADER_SIZE as u64
        + auth_block_size
        + descriptors_offset;
    if descriptors_size > 16 * 1024 * 1024 || desc_start + descriptors_size > image_size {
        return Err(WorkerError::msg("Invalid AVB descriptor bounds."));
    }

    file.seek(SeekFrom::Start(desc_start))?;
    let mut blob = vec![0u8; descriptors_size as usize];
    file.read_exact(&mut blob)?;

    let mut descriptors = Vec::new();
    let mut off = 0usize;
    while off + 16 <= blob.len() {
        let tag = be64(&blob[off..off + 8]);
        let nb_following = be64(&blob[off + 8..off + 16]) as usize;
        if off + 16 + nb_following > blob.len() {
            return Err(WorkerError::msg("Truncated AVB descriptor."));
        }
        descriptors.push((tag, blob[off..off + 16 + nb_following].to_vec()));
        off += 16 + nb_following;
    }

    Ok(ParsedImage {
        required_minor,
        descriptors,
    })
}

fn descriptor_dedup_key(tag: u64, raw: &[u8]) -> Option<String> {
    if raw.len() < 16 {
        return None;
    }
    let data = &raw[16..];
    match tag {
        // AvbHashtreeDescriptor: partition_name_len at data[44..48], name starts at data[64..]
        1 if data.len() >= 64 => {
            let name_len = be32(&data[44..48]) as usize;
            if 64 + name_len <= data.len() {
                let name = String::from_utf8_lossy(&data[64..64 + name_len]);
                return Some(format!("AvbHashtreeDescriptor_{name}"));
            }
            None
        }
        // AvbHashDescriptor: partition_name_len at data[12..16], name starts at data[24..]
        2 if data.len() >= 24 => {
            let name_len = be32(&data[12..16]) as usize;
            if 24 + name_len <= data.len() {
                let name = String::from_utf8_lossy(&data[24..24 + name_len]);
                return Some(format!("AvbHashDescriptor_{name}"));
            }
            None
        }
        // AvbChainPartitionDescriptor: rollback_index_location(4), partition_name_len at data[4..8], name at data[12..]
        4 if data.len() >= 12 => {
            let name_len = be32(&data[4..8]) as usize;
            if 12 + name_len <= data.len() {
                let name = String::from_utf8_lossy(&data[12..12 + name_len]);
                return Some(format!("AvbChainPartitionDescriptor_{name}"));
            }
            None
        }
        _ => None,
    }
}

pub fn make_vbmeta_image(
    output: &Path,
    include_descriptors_from_image: &[PathBuf],
    flags: u32,
    rollback_index: u64,
    padding_size: usize,
) -> Result<()> {
    let mut required_minor = 0u32;
    let mut encoded_descriptors = Vec::new();
    let mut keyed_descriptors: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for img_path in include_descriptors_from_image {
        let parsed = parse_vbmeta_image(img_path)?;
        required_minor = required_minor.max(parsed.required_minor);
        for (tag, raw) in parsed.descriptors {
            if let Some(key) = descriptor_dedup_key(tag, &raw) {
                keyed_descriptors.insert(key, raw);
            } else {
                encoded_descriptors.extend_from_slice(&raw);
            }
        }
    }
    for (_, raw) in keyed_descriptors {
        encoded_descriptors.extend_from_slice(&raw);
    }

    let aux_size = round_to_multiple(encoded_descriptors.len(), 64);
    let mut hdr = vec![0u8; AVB_HEADER_SIZE];
    hdr[0..4].copy_from_slice(AVB_MAGIC);
    hdr[4..8].copy_from_slice(&AVB_VERSION_MAJOR.to_be_bytes());
    hdr[8..12].copy_from_slice(&required_minor.to_be_bytes());
    // authentication_data_block_size = 0 (bytes 12..20)
    hdr[20..28].copy_from_slice(&(aux_size as u64).to_be_bytes());
    // algorithm_type = 0 (NONE) at 28..32; hash/sig/key/pkmd = 0 (32..92)
    // descriptors_offset = 0 (92..100)
    hdr[100..108].copy_from_slice(&(encoded_descriptors.len() as u64).to_be_bytes());
    hdr[108..116].copy_from_slice(&rollback_index.to_be_bytes());
    hdr[116..120].copy_from_slice(&flags.to_be_bytes());
    // rollback_index_location = 0 (120..124)
    let rel_len = AVB_RELEASE_STRING.len().min(47);
    hdr[124..124 + rel_len].copy_from_slice(&AVB_RELEASE_STRING[..rel_len]);

    let mut blob = Vec::with_capacity(AVB_HEADER_SIZE + aux_size);
    blob.extend_from_slice(&hdr);
    blob.extend_from_slice(&encoded_descriptors);
    blob.resize(AVB_HEADER_SIZE + aux_size, 0);

    if padding_size > 0 {
        let padded = round_to_multiple(blob.len(), padding_size);
        blob.resize(padded, 0);
    }

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut out = File::create(output)?;
    out.write_all(&blob)?;
    out.flush()?;
    Ok(())
}

pub fn run_avbtool_cli(args: &[String]) -> i32 {
    let Some(subcmd) = args.first().map(String::as_str) else {
        eprintln!("ERROR: Missing avbtool subcommand");
        return 2;
    };
    if subcmd != "make_vbmeta_image" {
        eprintln!("ERROR: Unsupported avbtool subcommand: {subcmd}");
        return 2;
    }

    let mut output: Option<PathBuf> = None;
    let mut includes: Vec<PathBuf> = Vec::new();
    let mut flags: u32 = 0;
    let mut rollback_index: u64 = 0;
    let mut padding_size: usize = 0;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--output" => {
                i += 1;
                output = args.get(i).map(PathBuf::from);
            }
            "--include_descriptors_from_image" => {
                i += 1;
                if let Some(p) = args.get(i) {
                    includes.push(PathBuf::from(p));
                }
            }
            "--flags" => {
                i += 1;
                let Ok(v) = args.get(i).map(String::as_str).unwrap_or("").parse::<u32>() else {
                    eprintln!("ERROR: Invalid --flags value");
                    return 2;
                };
                flags = v;
            }
            "--rollback_index" => {
                i += 1;
                let Ok(v) = args.get(i).map(String::as_str).unwrap_or("").parse::<u64>() else {
                    eprintln!("ERROR: Invalid --rollback_index value");
                    return 2;
                };
                rollback_index = v;
            }
            "--padding_size" => {
                i += 1;
                let Ok(v) = args.get(i).map(String::as_str).unwrap_or("").parse::<usize>() else {
                    eprintln!("ERROR: Invalid --padding_size value");
                    return 2;
                };
                padding_size = v;
            }
            "--algorithm" => {
                i += 1;
                if args.get(i).map(String::as_str) != Some("NONE") {
                    eprintln!("ERROR: Only --algorithm NONE is supported by native avbtool");
                    return 2;
                }
            }
            other => {
                eprintln!("ERROR: Unsupported avbtool option: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(out_path) = output else {
        eprintln!("ERROR: --output is required");
        return 2;
    };
    match make_vbmeta_image(&out_path, &includes, flags, rollback_index, padding_size) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ERROR: {e}");
            1
        }
    }
}
