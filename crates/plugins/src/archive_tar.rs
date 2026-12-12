//! Hardened pure-Rust TAR (USTAR + PAX + GNU LongName) extractor.
//!
//! Enforces strict header budgets, fail-closed panic-free PAX parsing, checked
//! base-256 numeric parsing, zero-size enforcement on directory and `.` entries,
//! checked padding arithmetic, and bounded stream decompression.

use std::fs;
use std::io::Read;
use std::path::Path;

use super::{
    copy_bounded_to_file, ensure_safe_parent_dirs, sanitize_archive_rel_path, ExtractBudget,
};

const MAX_PAX_HEADER_BYTES: u64 = 1024 * 1024;
const MAX_GNU_LONGNAME_BYTES: u64 = 64 * 1024;

pub(super) fn extract_tar_stream<R: Read>(
    reader: &mut R,
    dest_dir: &Path,
    budget: &mut ExtractBudget,
) -> Result<(), String> {
    let mut header = [0u8; 512];
    let mut pending_pax_path: Option<String> = None;
    let mut pending_pax_size: Option<u64> = None;
    let mut pending_gnu_name: Option<String> = None;

    loop {
        let filled = read_exact_or_eof(reader, &mut header)?;
        if filled == 0 {
            break;
        }
        if filled < 512 {
            return Err("truncated tar header block".into());
        }
        if header.iter().all(|b| *b == 0) {
            break;
        }
        budget.reserve_header()?;
        verify_tar_checksum(&header)?;

        let typeflag = header[156];
        let header_size = parse_tar_number(&header[124..136])?;
        let entry_size = pending_pax_size.take().unwrap_or(header_size);
        let pad = (512 - (entry_size % 512)) % 512;

        // PAX extended header (`x`) or global PAX (`g`) or GNU LongName (`L`).
        if typeflag == b'x' || typeflag == b'g' {
            if entry_size > MAX_PAX_HEADER_BYTES {
                return Err("PAX header exceeds 1 MiB safety limit".into());
            }
            let mut pax_bytes = vec![0u8; entry_size as usize];
            reader
                .read_exact(&mut pax_bytes)
                .map_err(|e| format!("read PAX header: {e}"))?;
            discard_exact(reader, pad)?;
            if typeflag == b'x' {
                parse_pax_records(&pax_bytes, &mut pending_pax_path, &mut pending_pax_size)?;
            }
            continue;
        }
        if typeflag == b'L' {
            if entry_size > MAX_GNU_LONGNAME_BYTES {
                return Err("GNU LongName header exceeds 64 KiB safety limit".into());
            }
            let mut name_bytes = vec![0u8; entry_size as usize];
            reader
                .read_exact(&mut name_bytes)
                .map_err(|e| format!("read GNU LongName: {e}"))?;
            discard_exact(reader, pad)?;
            let raw = String::from_utf8(name_bytes)
                .map_err(|_| "non-UTF-8 GNU LongName in tar archive".to_string())?;
            pending_gnu_name = Some(raw.trim_end_matches('\0').to_string());
            continue;
        }

        let raw_name = pending_pax_path
            .take()
            .or_else(|| pending_gnu_name.take())
            .unwrap_or_else(|| parse_ustar_name(&header));

        match typeflag {
            b'0' | 0 => {
                let Some(rel) = sanitize_archive_rel_path(&raw_name)? else {
                    if entry_size != 0 {
                        return Err(format!(
                            "archive rejected root '.' entry '{raw_name}' with non-zero size ({entry_size})"
                        ));
                    }
                    let skip = entry_size
                        .checked_add(pad)
                        .ok_or_else(|| "tar entry size overflow".to_string())?;
                    discard_exact(reader, skip)?;
                    continue;
                };
                let _total_with_pad = entry_size
                    .checked_add(pad)
                    .ok_or_else(|| "tar entry size overflow".to_string())?;
                let max_bytes = budget.reserve_file(Some(entry_size))?;
                let dest_path = ensure_safe_parent_dirs(dest_dir, &rel)?;
                let mut entry_reader = reader.take(entry_size);
                let (written, _) = copy_bounded_to_file(&mut entry_reader, &dest_path, max_bytes)?;
                if written != entry_size {
                    let _ = fs::remove_file(&dest_path);
                    return Err("truncated tar file entry".into());
                }
                budget.commit_bytes(written)?;
                discard_exact(reader, pad)?;
            }
            b'5' => {
                if entry_size != 0 {
                    return Err(format!(
                        "archive rejected directory entry '{raw_name}' with non-zero size ({entry_size})"
                    ));
                }
                budget.reserve_dir()?;
                if let Some(rel) = sanitize_archive_rel_path(&raw_name)? {
                    let dir_path = ensure_safe_parent_dirs(dest_dir, &rel)?;
                    if !dir_path.exists() {
                        fs::create_dir(&dir_path)
                            .map_err(|e| format!("create dir '{}': {e}", dir_path.display()))?;
                    }
                }
                let skip = entry_size
                    .checked_add(pad)
                    .ok_or_else(|| "tar directory entry size overflow".to_string())?;
                discard_exact(reader, skip)?;
            }
            b'1' | b'2' => {
                return Err(format!(
                    "archive rejected forbidden symlink/hardlink entry '{raw_name}'"
                ));
            }
            b'3' | b'4' | b'6' => {
                return Err(format!(
                    "archive rejected forbidden device/FIFO entry '{raw_name}'"
                ));
            }
            other => {
                return Err(format!(
                    "archive rejected unsupported tar entry type 0x{other:02x} for '{raw_name}'"
                ));
            }
        }
    }
    Ok(())
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, String> {
    let mut total = 0;
    while total < buf.len() {
        let n = reader
            .read(&mut buf[total..])
            .map_err(|e| format!("read tar stream: {e}"))?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

fn discard_exact<R: Read>(reader: &mut R, mut remaining: u64) -> Result<(), String> {
    let mut sink = [0u8; 4096];
    while remaining > 0 {
        let chunk = (remaining as usize).min(sink.len());
        let n = reader
            .read(&mut sink[..chunk])
            .map_err(|e| format!("skip tar padding: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while skipping tar entry padding".into());
        }
        remaining -= n as u64;
    }
    Ok(())
}

fn verify_tar_checksum(header: &[u8; 512]) -> Result<(), String> {
    let expected = parse_tar_number(&header[148..156])?;
    let mut sum: u64 = 0;
    for (idx, b) in header.iter().enumerate() {
        if (148..156).contains(&idx) {
            sum += b' ' as u64;
        } else {
            sum += *b as u64;
        }
    }
    if sum != expected {
        return Err("tar header checksum mismatch".into());
    }
    Ok(())
}

pub(super) fn parse_tar_number(field: &[u8]) -> Result<u64, String> {
    if let Some(&first) = field.first() {
        if (first & 0x80) != 0 {
            // GNU base-256 encoding: bit 6 (0x40) is sign bit; reject negative values.
            if (first & 0x40) != 0 {
                return Err("negative base-256 number in tar header".into());
            }
            let top_masked = first & 0x7F;
            let len = field.len();
            if len > 8 {
                if top_masked != 0 || field[1..len - 8].iter().any(|&b| b != 0) {
                    return Err("tar base-256 number overflows u64".into());
                }
                let mut val: u64 = 0;
                for &b in &field[len - 8..] {
                    val = (val << 8) | u64::from(b);
                }
                return Ok(val);
            }
            let mut val: u64 = u64::from(top_masked);
            for &b in &field[1..] {
                val = (val << 8) | u64::from(b);
            }
            return Ok(val);
        }
    }
    let s = std::str::from_utf8(field)
        .map_err(|_| "invalid octal number in tar header".to_string())?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| format!("invalid tar octal field '{s}'"))
}

fn parse_ustar_name(header: &[u8; 512]) -> String {
    let name = read_cstr(&header[0..100]);
    let prefix = read_cstr(&header[345..500]);
    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

fn read_cstr(slice: &[u8]) -> String {
    let end = slice.iter().position(|b| *b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

pub(super) fn parse_pax_records(
    data: &[u8],
    out_path: &mut Option<String>,
    out_size: &mut Option<u64>,
) -> Result<(), String> {
    let mut pos = 0usize;
    while pos < data.len() {
        let sp = data[pos..]
            .iter()
            .position(|b| *b == b' ')
            .ok_or_else(|| "malformed PAX record: missing length delimiter".to_string())?;
        let len_str = std::str::from_utf8(&data[pos..pos + sp])
            .map_err(|_| "malformed PAX record: non-UTF-8 length".to_string())?;
        let rec_len = len_str
            .parse::<usize>()
            .map_err(|_| format!("malformed PAX record: invalid length '{len_str}'"))?;
        if rec_len <= sp + 1 {
            return Err(format!(
                "malformed PAX record: length {rec_len} too small for header"
            ));
        }
        let end = pos
            .checked_add(rec_len)
            .ok_or_else(|| "malformed PAX record: length overflow".to_string())?;
        if end > data.len() {
            return Err("malformed PAX record: length exceeds PAX block".into());
        }
        let kv = &data[pos + sp + 1..end];
        let line = std::str::from_utf8(kv)
            .map_err(|_| "malformed PAX record: non-UTF-8 payload".to_string())?;
        let trimmed = line.trim_end_matches('\n');
        let (k, v) = trimmed
            .split_once('=')
            .ok_or_else(|| "malformed PAX record: missing '=' separator".to_string())?;
        if k == "path" {
            *out_path = Some(v.to_string());
        } else if k == "size" {
            let sz = v
                .parse::<u64>()
                .map_err(|_| format!("malformed PAX record: invalid size '{v}'"))?;
            *out_size = Some(sz);
        }
        pos = end;
    }
    Ok(())
}
