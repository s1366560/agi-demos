//! Safe bounded pure-Rust `.tar.gz` and `.zip` archive extraction for remote
//! and local plugin installs.
//!
//! Security properties:
//! - Magic-byte format detection (`.tar.gz` gzip + USTAR/PAX/GNU LongName; `.zip` Store/Deflate + CRC-32).
//! - Hard decompression-bomb caps: 68 MiB total decompressed TAR stream, 64 MiB total extracted,
//!   16 MiB/file, 2048 files+directories, 8192 total headers, 32 directory depth.
//! - Fail-closed rejection of symlinks, hardlinks, devices, FIFOs, encrypted ZIP entries,
//!   ZIP64 sentinels, ZIP CD-vs-Local header mismatches, malformed PAX records, base-256 overflows,
//!   path traversal (`..`), absolute paths, backslashes (`\`), drive prefixes, NUL bytes,
//!   and intermediate symlinks.
//! - Automatic single-root wrapper directory unwrap (supporting `package.json` for DSH tarballs
//!   and ignoring `__MACOSX`).

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::read::GzDecoder;

#[path = "archive_tar.rs"]
mod archive_tar;
#[path = "archive_zip.rs"]
mod archive_zip;

pub const MAX_ARCHIVE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_ARCHIVE_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_ARCHIVE_FILES: usize = 2048;
pub const MAX_ARCHIVE_HEADERS: usize = 8192;
pub const MAX_TAR_STREAM_BYTES: u64 = 68 * 1024 * 1024;
pub const MAX_ARCHIVE_DEPTH: usize = 32;

/// Hard-capped `Read` wrapper preventing unbounded TAR/GZIP stream decompression
/// (including directory-size bombs, zero-padding floods, and repeated PAX headers).
pub(crate) struct BoundedReader<R> {
    inner: R,
    read_bytes: u64,
    limit: u64,
}

impl<R: Read> BoundedReader<R> {
    pub(crate) fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            read_bytes: 0,
            limit,
        }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read_bytes = self.read_bytes.saturating_add(n as u64);
        if self.read_bytes > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive decompressed stream exceeded safety cap ({} bytes)",
                    self.limit
                ),
            ));
        }
        Ok(n)
    }
}

#[derive(Debug, Default)]
pub(crate) struct ExtractBudget {
    files: usize,
    headers: usize,
    total_bytes: u64,
}

impl ExtractBudget {
    pub(crate) fn reserve_header(&mut self) -> Result<(), String> {
        self.headers = self.headers.saturating_add(1);
        if self.headers > MAX_ARCHIVE_HEADERS {
            return Err(format!(
                "archive exceeds maximum header count ({MAX_ARCHIVE_HEADERS})"
            ));
        }
        Ok(())
    }

    pub(crate) fn reserve_dir(&mut self) -> Result<(), String> {
        self.files = self.files.saturating_add(1);
        if self.files > MAX_ARCHIVE_FILES {
            return Err(format!(
                "archive exceeds maximum file/directory count ({MAX_ARCHIVE_FILES})"
            ));
        }
        Ok(())
    }

    pub(crate) fn reserve_file(&mut self, declared_size: Option<u64>) -> Result<u64, String> {
        self.files = self.files.saturating_add(1);
        if self.files > MAX_ARCHIVE_FILES {
            return Err(format!(
                "archive exceeds maximum file/directory count ({MAX_ARCHIVE_FILES})"
            ));
        }
        let remaining_total = MAX_ARCHIVE_TOTAL_BYTES.saturating_sub(self.total_bytes);
        if let Some(sz) = declared_size {
            if sz > MAX_ARCHIVE_FILE_BYTES {
                return Err(format!(
                    "archive entry exceeds maximum single-file size ({MAX_ARCHIVE_FILE_BYTES} bytes)"
                ));
            }
            if sz > remaining_total {
                return Err(format!(
                    "archive exceeds maximum total extracted size ({MAX_ARCHIVE_TOTAL_BYTES} bytes)"
                ));
            }
        }
        Ok(MAX_ARCHIVE_FILE_BYTES.min(remaining_total))
    }

    pub(crate) fn commit_bytes(&mut self, written: u64) -> Result<(), String> {
        if written > MAX_ARCHIVE_FILE_BYTES {
            return Err(format!(
                "archive entry exceeded single-file size cap ({MAX_ARCHIVE_FILE_BYTES} bytes)"
            ));
        }
        self.total_bytes = self.total_bytes.saturating_add(written);
        if self.total_bytes > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(format!(
                "archive exceeded total extracted size cap ({MAX_ARCHIVE_TOTAL_BYTES} bytes)"
            ));
        }
        Ok(())
    }
}

/// Extract a `.tar.gz`, `.tgz`, `.tar`, or `.zip` plugin archive safely into `dest_dir`.
pub fn extract_archive_safe(bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    if bytes.len() < 4 {
        return Err("archive is empty or truncated".into());
    }
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("create extraction dir '{}': {e}", dest_dir.display()))?;

    let mut budget = ExtractBudget::default();
    if bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut gz = BoundedReader::new(GzDecoder::new(Cursor::new(bytes)), MAX_TAR_STREAM_BYTES);
        archive_tar::extract_tar_stream(&mut gz, dest_dir, &mut budget)?;
    } else if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        archive_zip::extract_zip_bytes(bytes, dest_dir, &mut budget)?;
    } else if bytes.len() >= 263 && &bytes[257..262] == b"ustar" {
        let mut tar = BoundedReader::new(Cursor::new(bytes), MAX_TAR_STREAM_BYTES);
        archive_tar::extract_tar_stream(&mut tar, dest_dir, &mut budget)?;
    } else {
        return Err("unsupported plugin archive format (expected .tar.gz or .zip)".into());
    }

    unwrap_single_root_wrapper(dest_dir)?;
    Ok(())
}

pub(crate) fn sanitize_archive_rel_path(raw: &str) -> Result<Option<PathBuf>, String> {
    if raw.contains('\0') {
        return Err("archive entry path contains NUL byte".into());
    }
    if raw.contains('\\') {
        return Err(format!(
            "archive entry path '{raw}' contains forbidden backslash"
        ));
    }
    let trimmed = raw.trim_start_matches("./");
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    if trimmed.starts_with('/') {
        return Err(format!("archive entry path '{raw}' must be relative"));
    }
    // Reject Windows drive letter prefixes such as `C:` even on POSIX hosts.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!(
            "archive entry path '{raw}' contains forbidden drive prefix"
        ));
    }

    let mut clean = PathBuf::new();
    let mut depth = 0usize;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    return Err(format!("archive entry path '{raw}' has invalid component"));
                }
                depth += 1;
                if depth > MAX_ARCHIVE_DEPTH {
                    return Err(format!(
                        "archive entry path '{raw}' exceeds max depth ({MAX_ARCHIVE_DEPTH})"
                    ));
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "archive entry path '{raw}' attempts directory traversal"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(clean))
    }
}

pub(crate) fn ensure_safe_parent_dirs(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    if let Some(parent) = rel.parent() {
        for comp in parent.components() {
            let Component::Normal(part) = comp else {
                return Err("invalid archive parent component".into());
            };
            cur.push(part);
            if cur.exists() {
                let meta = fs::symlink_metadata(&cur)
                    .map_err(|e| format!("stat '{}': {e}", cur.display()))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(format!(
                        "archive extraction refused non-directory or symlink path '{}'",
                        cur.display()
                    ));
                }
            } else {
                fs::create_dir(&cur).map_err(|e| format!("mkdir '{}': {e}", cur.display()))?;
            }
        }
    }
    let full = root.join(rel);
    if let Ok(meta) = fs::symlink_metadata(&full) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "archive extraction refused symlink target '{}'",
                full.display()
            ));
        }
    }
    Ok(full)
}

pub(crate) fn copy_bounded_to_file<R: Read>(
    reader: R,
    dest_path: &Path,
    max_bytes: u64,
) -> Result<(u64, u32), String> {
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let mut file = File::create(dest_path)
        .map_err(|e| format!("create extracted file '{}': {e}", dest_path.display()))?;
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    let mut crc = Crc32::new();
    loop {
        let n = limited
            .read(&mut buf)
            .map_err(|e| format!("read archive stream: {e}"))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            let _ = fs::remove_file(dest_path);
            return Err(format!(
                "archive decompression exceeded safety cap ({max_bytes} bytes)"
            ));
        }
        crc.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| format!("write '{}': {e}", dest_path.display()))?;
    }
    Ok((total, crc.finalize()))
}

pub(crate) struct Crc32 {
    state: u32,
}

impl Crc32 {
    pub(crate) fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub(crate) fn update(&mut self, data: &[u8]) {
        for &byte in data {
            let mut c = (self.state ^ u32::from(byte)) & 0xFF;
            for _ in 0..8 {
                if c & 1 != 0 {
                    c = 0xEDB8_8320 ^ (c >> 1);
                } else {
                    c >>= 1;
                }
            }
            self.state = c ^ (self.state >> 8);
        }
    }

    pub(crate) fn finalize(self) -> u32 {
        !self.state
    }
}

fn has_root_manifest(dir: &Path) -> bool {
    [
        "agistack-plugin.json",
        "plugin.json",
        "manifest.json",
        "package.json",
    ]
    .iter()
    .any(|name| dir.join(name).is_file())
}

fn unwrap_single_root_wrapper(dest_dir: &Path) -> Result<(), String> {
    if has_root_manifest(dest_dir) {
        return Ok(());
    }
    let mut dirs = Vec::new();
    let mut files = 0usize;
    let entries = fs::read_dir(dest_dir)
        .map_err(|e| format!("read extracted dir '{}': {e}", dest_dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == "__MACOSX" {
            let _ = fs::remove_dir_all(entry.path());
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        } else {
            files += 1;
        }
    }
    if files == 0 && dirs.len() == 1 && has_root_manifest(&dirs[0]) {
        let wrapper = dirs.remove(0);
        let tmp = dest_dir.join(format!(".unwrap-{}", uuid::Uuid::new_v4().simple()));
        fs::rename(&wrapper, &tmp).map_err(|e| format!("rename wrapper dir: {e}"))?;
        let inner = fs::read_dir(&tmp).map_err(|e| format!("read wrapper dir: {e}"))?;
        for item in inner.flatten() {
            let target = dest_dir.join(item.file_name());
            fs::rename(item.path(), &target)
                .map_err(|e| format!("hoist '{}': {e}", target.display()))?;
        }
        let _ = fs::remove_dir_all(&tmp);
    }
    Ok(())
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
