//! Shared SQL escaping, UTF-8 prefix bounds, and blob digest validation helpers.

use std::time::{SystemTime, UNIX_EPOCH};

/// Escape SQLite `LIKE` metacharacters (`\`, `%`, `_`) for use with `ESCAPE '\'`.
pub(crate) fn escape_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("\\%"),
            '_' => out.push_str("\\_"),
            c => out.push(c),
        }
    }
    out
}

/// Build an escaped SQLite `LIKE` prefix pattern (`<escaped>%`) for `ESCAPE '\'`.
pub(crate) fn escape_like_prefix(prefix: &str) -> String {
    let mut out = escape_like_pattern(prefix);
    out.push('%');
    out
}

/// Exclusive UTF-8/BINARY lexicographic upper bound for prefix range scans.
///
/// For any UTF-8 string `s`:
/// `s.starts_with(prefix)` iff `s >= prefix && upper.map_or(true, |u| s < u)`.
pub(crate) fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let next_u32 = match last as u32 {
            0xD7FF => 0xE000, // skip UTF-16 surrogate gap
            u if u < char::MAX as u32 => u + 1,
            _ => continue,
        };
        if let Some(next_ch) = char::from_u32(next_u32) {
            chars.push(next_ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Strict lowercase 64-character SHA-256 hex check used before unlinking blob files.
pub(crate) fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn unix_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
