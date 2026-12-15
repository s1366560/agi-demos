//! Hardened pure-Rust ZIP (Store + Deflate + CRC-32 + Central Directory) extractor.
//!
//! Enforces ZIP64 sentinel rejection, upfront entry count caps, directory count budgets,
//! zero-size directory enforcement, Central Directory vs Local File Header cross-validation
//! (encryption flags, compression method, filename bytes), checked offset arithmetic,
//! Store size equality, and exact decompressed byte + CRC-32 verification.

use std::fs;
use std::io::Cursor;
use std::path::Path;

use flate2::read::DeflateDecoder;

use super::{
    copy_bounded_to_file, ensure_safe_parent_dirs, sanitize_archive_rel_path, ExtractBudget,
    MAX_ARCHIVE_FILES,
};

pub(super) fn extract_zip_bytes(
    bytes: &[u8],
    dest_dir: &Path,
    budget: &mut ExtractBudget,
) -> Result<(), String> {
    let eocd_pos = find_zip_eocd(bytes).ok_or_else(|| "invalid ZIP: missing EOCD".to_string())?;
    let disk_num = read_u16_le(bytes, eocd_pos + 4)?;
    let cd_disk = read_u16_le(bytes, eocd_pos + 6)?;
    let disk_entries = read_u16_le(bytes, eocd_pos + 8)?;
    let entry_count_u16 = read_u16_le(bytes, eocd_pos + 10)?;
    let cd_size_u32 = read_u32_le(bytes, eocd_pos + 12)?;
    let cd_offset_u32 = read_u32_le(bytes, eocd_pos + 16)?;

    if disk_num == 0xFFFF
        || cd_disk == 0xFFFF
        || disk_entries == 0xFFFF
        || entry_count_u16 == 0xFFFF
        || cd_size_u32 == 0xFFFF_FFFF
        || cd_offset_u32 == 0xFFFF_FFFF
    {
        return Err("unsupported ZIP64 archive".into());
    }
    if disk_num != 0 || cd_disk != 0 || disk_entries != entry_count_u16 {
        return Err("unsupported multi-disk ZIP archive".into());
    }

    let entry_count = entry_count_u16 as usize;
    if entry_count > MAX_ARCHIVE_FILES {
        return Err(format!(
            "archive exceeds maximum file/directory count ({MAX_ARCHIVE_FILES})"
        ));
    }

    let cd_size = cd_size_u32 as usize;
    let cd_offset = cd_offset_u32 as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| "invalid ZIP: central directory out of bounds".to_string())?;

    let mut pos = cd_offset;
    for _ in 0..entry_count {
        budget.reserve_header()?;
        let hdr_end = pos
            .checked_add(46)
            .ok_or_else(|| "invalid ZIP: central directory offset overflow".to_string())?;
        if hdr_end > cd_end || &bytes[pos..pos + 4] != b"PK\x01\x02" {
            return Err("invalid ZIP: malformed central directory header".into());
        }
        let version_made_by = read_u16_le(bytes, pos + 4)?;
        let flags = read_u16_le(bytes, pos + 8)?;
        let method = read_u16_le(bytes, pos + 10)?;
        let expected_crc = read_u32_le(bytes, pos + 16)?;
        let comp_size_u32 = read_u32_le(bytes, pos + 20)?;
        let uncomp_size_u32 = read_u32_le(bytes, pos + 24)?;
        let name_len = read_u16_le(bytes, pos + 28)? as usize;
        let extra_len = read_u16_le(bytes, pos + 30)? as usize;
        let comment_len = read_u16_le(bytes, pos + 32)? as usize;
        let ext_attrs = read_u32_le(bytes, pos + 38)?;
        let local_offset_u32 = read_u32_le(bytes, pos + 42)?;

        if comp_size_u32 == 0xFFFF_FFFF
            || uncomp_size_u32 == 0xFFFF_FFFF
            || local_offset_u32 == 0xFFFF_FFFF
        {
            return Err("unsupported ZIP64 entry".into());
        }

        let comp_size = comp_size_u32 as usize;
        let uncomp_size = u64::from(uncomp_size_u32);
        let local_offset = local_offset_u32 as usize;

        let name_end = hdr_end
            .checked_add(name_len)
            .ok_or_else(|| "invalid ZIP: name length overflow".to_string())?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "invalid ZIP: entry size overflow".to_string())?;
        if next_pos > cd_end {
            return Err("invalid ZIP: truncated central directory entry".into());
        }
        let raw_name = std::str::from_utf8(&bytes[hdr_end..name_end])
            .map_err(|_| "invalid ZIP: non-UTF-8 entry path".to_string())?;
        pos = next_pos;

        if (flags & 0x0001) != 0 {
            return Err(format!("archive rejected encrypted ZIP entry '{raw_name}'"));
        }

        let unix_mode = (ext_attrs >> 16) & 0o170000;
        let is_unix_origin = (version_made_by >> 8) == 3 || unix_mode != 0;
        if is_unix_origin && unix_mode == 0o120000 {
            return Err(format!(
                "archive rejected forbidden ZIP symlink entry '{raw_name}'"
            ));
        }
        if is_unix_origin && matches!(unix_mode, 0o010000 | 0o020000 | 0o060000 | 0o140000) {
            return Err(format!(
                "archive rejected forbidden ZIP special file '{raw_name}'"
            ));
        }

        // Cross-validate Local File Header against Central Directory for EVERY entry.
        let local_hdr_end = local_offset
            .checked_add(30)
            .ok_or_else(|| "invalid ZIP: local header offset overflow".to_string())?;
        if local_hdr_end > bytes.len() || &bytes[local_offset..local_offset + 4] != b"PK\x03\x04" {
            return Err(format!(
                "invalid ZIP: malformed local header for '{raw_name}'"
            ));
        }
        let local_flags = read_u16_le(bytes, local_offset + 6)?;
        if (local_flags & 0x0001) != 0 {
            return Err(format!(
                "archive rejected encrypted ZIP local header for '{raw_name}'"
            ));
        }
        let local_method = read_u16_le(bytes, local_offset + 8)?;
        if local_method != method {
            return Err(format!(
                "invalid ZIP: local header method mismatch for '{raw_name}' (cd={method}, local={local_method})"
            ));
        }
        let local_name_len = read_u16_le(bytes, local_offset + 26)? as usize;
        let local_extra_len = read_u16_le(bytes, local_offset + 28)? as usize;
        let local_name_end = local_hdr_end
            .checked_add(local_name_len)
            .ok_or_else(|| "invalid ZIP: local name length overflow".to_string())?;
        let data_start = local_name_end
            .checked_add(local_extra_len)
            .ok_or_else(|| "invalid ZIP: local extra length overflow".to_string())?;
        if data_start > bytes.len() {
            return Err(format!(
                "invalid ZIP: truncated local header for '{raw_name}'"
            ));
        }
        if &bytes[local_hdr_end..local_name_end] != raw_name.as_bytes() {
            return Err(format!(
                "invalid ZIP: local header filename mismatch for '{raw_name}'"
            ));
        }

        let is_dir = raw_name.ends_with('/') || (is_unix_origin && unix_mode == 0o040000);
        if is_dir {
            if comp_size != 0 || uncomp_size != 0 {
                return Err(format!(
                    "archive rejected ZIP directory entry '{raw_name}' with non-zero size"
                ));
            }
            budget.reserve_dir()?;
            if let Some(rel) = sanitize_archive_rel_path(raw_name.trim_end_matches('/'))? {
                let dir_path = ensure_safe_parent_dirs(dest_dir, &rel)?;
                if !dir_path.exists() {
                    fs::create_dir(&dir_path)
                        .map_err(|e| format!("create dir '{}': {e}", dir_path.display()))?;
                }
            }
            continue;
        }

        let Some(rel) = sanitize_archive_rel_path(raw_name)? else {
            if comp_size != 0 || uncomp_size != 0 {
                return Err(format!(
                    "archive rejected root '.' ZIP entry '{raw_name}' with non-zero size"
                ));
            }
            continue;
        };
        let max_bytes = budget.reserve_file(Some(uncomp_size))?;
        if method == 0 && (comp_size as u64) != uncomp_size {
            return Err(format!(
                "invalid ZIP: Store entry '{raw_name}' compressed/uncompressed size mismatch"
            ));
        }
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "invalid ZIP: compressed size overflow".to_string())?;
        if data_end > bytes.len() {
            return Err(format!(
                "invalid ZIP: entry '{raw_name}' compressed data out of bounds"
            ));
        }
        let comp_slice = &bytes[data_start..data_end];
        let dest_path = ensure_safe_parent_dirs(dest_dir, &rel)?;

        let (written, actual_crc) = match method {
            0 => copy_bounded_to_file(Cursor::new(comp_slice), &dest_path, max_bytes)?,
            8 => {
                let decoder = DeflateDecoder::new(Cursor::new(comp_slice));
                copy_bounded_to_file(decoder, &dest_path, max_bytes)?
            }
            other => {
                return Err(format!(
                    "unsupported ZIP compression method {other} for '{raw_name}'"
                ));
            }
        };
        if written != uncomp_size {
            let _ = fs::remove_file(&dest_path);
            return Err(format!(
                "invalid ZIP: decompressed size mismatch for '{raw_name}' (expected {uncomp_size}, got {written})"
            ));
        }
        if actual_crc != expected_crc {
            let _ = fs::remove_file(&dest_path);
            return Err(format!("ZIP CRC-32 mismatch for '{raw_name}'"));
        }
        budget.commit_bytes(written)?;
    }

    Ok(())
}

fn find_zip_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_start = bytes.len().saturating_sub(22 + 65_535);
    for idx in (min_start..=bytes.len() - 22).rev() {
        if &bytes[idx..idx + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([bytes[idx + 20], bytes[idx + 21]]) as usize;
            if idx + 22 + comment_len == bytes.len() {
                return Some(idx);
            }
        }
    }
    None
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| "ZIP u16 offset overflow".to_string())?;
    if end > bytes.len() {
        return Err("truncated ZIP u16 field".into());
    }
    Ok(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "ZIP u32 offset overflow".to_string())?;
    if end > bytes.len() {
        return Err("truncated ZIP u32 field".into());
    }
    Ok(u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]))
}
