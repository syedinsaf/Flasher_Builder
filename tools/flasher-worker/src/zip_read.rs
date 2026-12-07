use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use flate2::read::DeflateDecoder;

use crate::error::{Result, WorkerError};

const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_EOCD_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const LOCAL_FILE_SIG: u32 = 0x0403_4b50;
const ZIP64_EXTRA_ID: u16 = 0x0001;

#[derive(Clone, Debug)]
pub struct ZipEntry {
    pub compression_method: u16,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub local_header_offset: u64,
}

pub struct ZipReader<R: Read + Seek> {
    reader: R,
    entries: HashMap<String, ZipEntry>,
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

impl<R: Read + Seek> ZipReader<R> {
    pub fn open(mut reader: R) -> Result<Self> {
        let file_len = reader.seek(SeekFrom::End(0))?;
        if file_len < 22 {
            return Err(WorkerError::msg("File is not a ZIP archive."));
        }
        let search_len = file_len.min(65_557) as usize;
        let search_start = file_len - search_len as u64;
        reader.seek(SeekFrom::Start(search_start))?;
        let mut tail = vec![0u8; search_len];
        reader.read_exact(&mut tail)?;

        let mut eocd_pos = None;
        for i in (0..=tail.len() - 22).rev() {
            if le32(&tail[i..i + 4]) == EOCD_SIG {
                let comment_len = le16(&tail[i + 20..i + 22]) as usize;
                if i + 22 + comment_len == tail.len() {
                    eocd_pos = Some(i);
                    break;
                }
            }
        }
        let eocd_idx = eocd_pos.ok_or_else(|| WorkerError::msg("End of central directory not found."))?;
        let eocd = &tail[eocd_idx..];

        let mut total_entries = le16(&eocd[10..12]) as u64;
        let mut cd_size = le32(&eocd[12..16]) as u64;
        let mut cd_offset = le32(&eocd[16..20]) as u64;

        let eocd_abs = search_start + eocd_idx as u64;
        if (total_entries == u16::MAX as u64
            || cd_size == u32::MAX as u64
            || cd_offset == u32::MAX as u64)
            && eocd_abs >= 20
        {
            reader.seek(SeekFrom::Start(eocd_abs - 20))?;
            let mut loc = [0u8; 20];
            reader.read_exact(&mut loc)?;
            if le32(&loc[0..4]) == ZIP64_EOCD_LOCATOR_SIG {
                let z64_offset = le64(&loc[8..16]);
                reader.seek(SeekFrom::Start(z64_offset))?;
                let mut z64 = [0u8; 56];
                reader.read_exact(&mut z64)?;
                if le32(&z64[0..4]) != ZIP64_EOCD_SIG {
                    return Err(WorkerError::msg("Invalid ZIP64 end of central directory."));
                }
                total_entries = le64(&z64[32..40]);
                cd_size = le64(&z64[40..48]);
                cd_offset = le64(&z64[48..56]);
            }
        }

        if cd_size > 32 * 1024 * 1024 || cd_offset + cd_size > file_len {
            return Err(WorkerError::msg("ZIP central directory is out of bounds."));
        }

        reader.seek(SeekFrom::Start(cd_offset))?;
        let mut cd_buf = vec![0u8; cd_size as usize];
        reader.read_exact(&mut cd_buf)?;

        let mut entries = HashMap::new();
        let mut pos = 0usize;
        for _ in 0..total_entries {
            if pos + 46 > cd_buf.len() {
                break;
            }
            let hdr = &cd_buf[pos..pos + 46];
            if le32(&hdr[0..4]) != CENTRAL_DIR_SIG {
                return Err(WorkerError::msg("Invalid ZIP central directory signature."));
            }
            let method = le16(&hdr[10..12]);
            let mut comp_size = le32(&hdr[20..24]) as u64;
            let mut uncomp_size = le32(&hdr[24..28]) as u64;
            let name_len = le16(&hdr[28..30]) as usize;
            let extra_len = le16(&hdr[30..32]) as usize;
            let comment_len = le16(&hdr[32..34]) as usize;
            let mut local_off = le32(&hdr[42..46]) as u64;
            pos += 46;
            if pos + name_len + extra_len + comment_len > cd_buf.len() {
                return Err(WorkerError::msg("Truncated ZIP central directory entry."));
            }
            let name = String::from_utf8_lossy(&cd_buf[pos..pos + name_len]).into_owned();
            let extra = &cd_buf[pos + name_len..pos + name_len + extra_len];
            pos += name_len + extra_len + comment_len;

            if comp_size == u32::MAX as u64
                || uncomp_size == u32::MAX as u64
                || local_off == u32::MAX as u64
            {
                let mut epos = 0usize;
                while epos + 4 <= extra.len() {
                    let id = le16(&extra[epos..epos + 2]);
                    let sz = le16(&extra[epos + 2..epos + 4]) as usize;
                    epos += 4;
                    if epos + sz > extra.len() {
                        break;
                    }
                    if id == ZIP64_EXTRA_ID {
                        let mut d = &extra[epos..epos + sz];
                        if uncomp_size == u32::MAX as u64 && d.len() >= 8 {
                            uncomp_size = le64(d);
                            d = &d[8..];
                        }
                        if comp_size == u32::MAX as u64 && d.len() >= 8 {
                            comp_size = le64(d);
                            d = &d[8..];
                        }
                        if local_off == u32::MAX as u64 && d.len() >= 8 {
                            local_off = le64(d);
                        }
                        break;
                    }
                    epos += sz;
                }
            }

            entries.insert(
                name,
                ZipEntry {
                    compression_method: method,
                    compressed_size: comp_size,
                    uncompressed_size: uncomp_size,
                    local_header_offset: local_off,
                },
            );
        }

        Ok(Self { reader, entries })
    }

    pub fn get(&self, name: &str) -> Result<&ZipEntry> {
        self.entries
            .get(name)
            .ok_or_else(|| WorkerError::msg(format!("There is no item named '{name}' in the archive")))
    }

    pub fn seek_entry_data(&mut self, name: &str) -> Result<ZipEntry> {
        let entry = self.get(name)?.clone();
        self.reader.seek(SeekFrom::Start(entry.local_header_offset))?;
        let mut lfh = [0u8; 30];
        self.reader.read_exact(&mut lfh)?;
        if le32(&lfh[0..4]) != LOCAL_FILE_SIG {
            return Err(WorkerError::msg("Invalid ZIP local file header."));
        }
        let name_len = le16(&lfh[26..28]) as u64;
        let extra_len = le16(&lfh[28..30]) as u64;
        self.reader
            .seek(SeekFrom::Start(entry.local_header_offset + 30 + name_len + extra_len))?;
        Ok(entry)
    }

    pub fn read_entry_bytes(&mut self, name: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let entry = self.seek_entry_data(name)?;
        if entry.uncompressed_size > max_bytes as u64 || entry.compressed_size > max_bytes as u64 {
            return Err(WorkerError::msg("ZIP entry exceeds maximum read size."));
        }
        let mut comp = vec![0u8; entry.compressed_size as usize];
        self.reader.read_exact(&mut comp)?;
        match entry.compression_method {
            0 => Ok(comp),
            8 => {
                let mut dec = DeflateDecoder::new(&comp[..]);
                let mut out = Vec::with_capacity(entry.uncompressed_size as usize);
                dec.read_to_end(&mut out)?;
                Ok(out)
            }
            other => Err(WorkerError::msg(format!(
                "Unsupported ZIP compression method: {other}"
            ))),
        }
    }

    pub fn reader_mut(&mut self) -> &mut R {
        &mut self.reader
    }
}
