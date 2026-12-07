use std::collections::HashSet;
use std::io::Read;

use crate::error::{Result, WorkerError};

enum WireValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut result = 0u64;
    for shift in (0..70).step_by(7) {
        if *pos >= data.len() {
            break;
        }
        let b = data[*pos];
        *pos += 1;
        result |= ((b & 127) as u64) << shift;
        if b < 128 {
            return Ok(result);
        }
    }
    Err(WorkerError::msg("Truncated payload manifest integer"))
}

fn parse_fields(data: &[u8]) -> Result<Vec<(u64, WireValue<'_>)>> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < data.len() {
        let tag = read_varint(data, &mut pos)?;
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 0 {
            return Err(WorkerError::msg("Invalid payload manifest field"));
        }
        let val = match wire {
            0 => WireValue::Varint(read_varint(data, &mut pos)?),
            1 | 2 | 5 => {
                let len = match wire {
                    2 => read_varint(data, &mut pos)? as usize,
                    1 => 8,
                    _ => 4,
                };
                let end = pos
                    .checked_add(len)
                    .ok_or_else(|| WorkerError::msg("Truncated payload manifest field"))?;
                if end > data.len() {
                    return Err(WorkerError::msg("Truncated payload manifest field"));
                }
                let slice = &data[pos..end];
                pos = end;
                WireValue::Bytes(slice)
            }
            _ => return Err(WorkerError::msg("Unsupported payload manifest field encoding")),
        };
        out.push((field, val));
    }
    Ok(out)
}

pub fn verify_full_payload<R: Read>(stream: &mut R, payload_size: u64) -> Result<usize> {
    let mut header = [0u8; 24];
    stream
        .read_exact(&mut header)
        .map_err(|_| WorkerError::msg("Invalid Android payload header"))?;
    if &header[0..4] != b"CrAU" {
        return Err(WorkerError::msg("Invalid Android payload header"));
    }
    let major = u64::from_be_bytes(header[4..12].try_into().unwrap());
    let length = u64::from_be_bytes(header[12..20].try_into().unwrap());
    let signature = u32::from_be_bytes(header[20..24].try_into().unwrap()) as u64;
    let data_start = 24u64
        .saturating_add(length)
        .saturating_add(signature);
    if major != 2 || length == 0 || length > 16 * 1024 * 1024 || data_start > payload_size {
        return Err(WorkerError::msg(
            "Invalid Android payload manifest size or version",
        ));
    }

    let mut manifest = vec![0u8; length as usize];
    stream
        .read_exact(&mut manifest)
        .map_err(|_| WorkerError::msg("Truncated payload manifest"))?;

    let top = parse_fields(&manifest)?;
    let mut block_size: u64 = 4096;
    for (field, val) in &top {
        if *field == 3 {
            match val {
                WireValue::Varint(v) if *v > 0 => block_size = *v,
                _ => return Err(WorkerError::msg("Invalid payload block size")),
            }
        }
    }

    let mut names: HashSet<Vec<u8>> = HashSet::new();
    for (field, val) in &top {
        if *field != 13 {
            continue;
        }
        let WireValue::Bytes(part_bytes) = val else {
            return Err(WorkerError::msg("Invalid or duplicate payload partition"));
        };
        let entries = parse_fields(part_bytes)?;
        let mut part_name: Option<&[u8]> = None;
        let mut info_bytes: &[u8] = &[];
        for (k, v) in &entries {
            match (*k, v) {
                (1, WireValue::Bytes(b)) => part_name = Some(b),
                (7, WireValue::Bytes(b)) => info_bytes = b,
                _ => {}
            }
        }
        let Some(name) = part_name.filter(|b| !b.is_empty()) else {
            return Err(WorkerError::msg("Invalid or duplicate payload partition"));
        };
        if !names.insert(name.to_vec()) {
            return Err(WorkerError::msg("Invalid or duplicate payload partition"));
        }

        let mut size: u64 = 0;
        for (k, v) in parse_fields(info_bytes)? {
            if k == 1 {
                if let WireValue::Varint(n) = v {
                    size = n;
                } else {
                    return Err(WorkerError::msg("Missing payload partition size"));
                }
            }
        }
        if size == 0 {
            return Err(WorkerError::msg("Missing payload partition size"));
        }

        let mut extents: Vec<(u64, u64)> = Vec::new();
        for (key, op_val) in &entries {
            if *key != 8 {
                continue;
            }
            let WireValue::Bytes(op_bytes) = op_val else {
                return Err(WorkerError::msg("Invalid payload operation"));
            };
            let values = parse_fields(op_bytes)?;
            let mut op_type: Option<u64> = None;
            let mut data_offset: u64 = 0;
            let mut data_len: u64 = 0;
            let mut has_src_extents = false;
            let mut has_src_len = false;
            let mut has_diff_sha = false;
            for (k, v) in &values {
                match (*k, v) {
                    (1, WireValue::Varint(t)) => op_type = Some(*t),
                    (2, WireValue::Varint(o)) => data_offset = *o,
                    (3, WireValue::Varint(l)) => data_len = *l,
                    (4, _) => has_src_extents = true,
                    (5, WireValue::Varint(n)) if *n != 0 => has_src_len = true,
                    (5, WireValue::Bytes(b)) if !b.is_empty() => has_src_len = true,
                    (9, WireValue::Varint(n)) if *n != 0 => has_diff_sha = true,
                    (9, WireValue::Bytes(b)) if !b.is_empty() => has_diff_sha = true,
                    _ => {}
                }
            }
            let op_t = op_type.unwrap_or(u64::MAX);
            if !matches!(op_t, 0 | 1 | 6 | 7 | 8 | 14) || has_src_extents || has_src_len || has_diff_sha {
                return Err(WorkerError::msg(
                    "Incremental payload operations require an older image",
                ));
            }
            if matches!(op_t, 0 | 1 | 8 | 14)
                && (data_len == 0 || data_start + data_offset + data_len > payload_size)
            {
                return Err(WorkerError::msg("Invalid payload operation data range"));
            }
            for (k, v) in &values {
                if *k != 6 {
                    continue;
                }
                let WireValue::Bytes(ext_bytes) = v else {
                    return Err(WorkerError::msg("Invalid payload destination extent"));
                };
                let mut start: Option<u64> = None;
                let mut count: Option<u64> = None;
                for (ek, ev) in parse_fields(ext_bytes)? {
                    if let WireValue::Varint(n) = ev {
                        if ek == 1 {
                            start = Some(n);
                        } else if ek == 2 {
                            count = Some(n);
                        }
                    }
                }
                match (start, count) {
                    (Some(s), Some(c)) if c > 0 => extents.push((s, s + c)),
                    _ => return Err(WorkerError::msg("Invalid payload destination extent")),
                }
            }
        }

        extents.sort_unstable();
        let mut end = 0u64;
        for (first, last) in extents {
            if first != end {
                return Err(WorkerError::msg(
                    "Payload does not contain a complete partition image",
                ));
            }
            end = last;
        }
        if end != size.div_ceil(block_size) {
            return Err(WorkerError::msg(
                "Payload does not contain a complete partition image",
            ));
        }
    }

    if names.is_empty() {
        return Err(WorkerError::msg("Payload has no partition images"));
    }
    Ok(names.len())
}
