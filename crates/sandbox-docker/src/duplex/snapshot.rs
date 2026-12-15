//! Validated in-memory TAR exchange with the isolated container's private layer.
//! Never extract agent-controlled paths to the host filesystem.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use agistack_core::{CoreError, CoreResult};
use tar::{Archive, Builder, EntryType, Header};

pub(super) const MAX_STREAM: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const MAX_FILES: usize = 256;
const MAX_TOTAL: usize = 2 * 1024 * 1024;
const MAX_FILE: usize = 256 * 1024;

pub type TextFiles = BTreeMap<String, String>;

fn invalid() -> CoreError {
    CoreError::Container("invalid or unsupported workspace snapshot".into())
}

fn validate_path(path: &str) -> CoreResult<()> {
    if path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').count() > 32
        || path.split('/').any(|part| {
            part.is_empty()
                || part.trim() != part
                || part.len() > 255
                || part.ends_with('.')
                || part.eq_ignore_ascii_case(".git")
                || part.starts_with(".wh.")
        })
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn check_files(files: &TextFiles) -> CoreResult<()> {
    if files.len() > MAX_FILES {
        return Err(invalid());
    }
    let mut total = 0;
    let mut names = BTreeSet::new();
    for (path, text) in files {
        validate_path(path)?;
        if !names.insert(path.to_lowercase()) || text.len() > MAX_FILE || text.contains('\0') {
            return Err(invalid());
        }
        total += text.len();
        if total > MAX_TOTAL {
            return Err(invalid());
        }
    }
    Ok(())
}

fn append(
    out: &mut Builder<Vec<u8>>,
    path: &str,
    file: Option<&str>,
    writable: bool,
) -> CoreResult<()> {
    let mut h = Header::new_gnu();
    h.set_entry_type(if file.is_some() {
        EntryType::Regular
    } else {
        EntryType::Directory
    });
    h.set_uid(if writable { 65532 } else { 0 });
    h.set_gid(if writable { 65532 } else { 0 });
    h.set_mode(match (file.is_some(), writable) {
        (true, true) => 0o644,
        (true, false) => 0o444,
        (false, true) => 0o755,
        (false, false) => 0o555,
    });
    let data = file.unwrap_or_default().as_bytes();
    h.set_size(data.len() as u64);
    h.set_mtime(0);
    out.append_data(&mut h, path, data).map_err(|_| invalid())
}

pub(super) fn pack(files: &TextFiles, writable: bool) -> CoreResult<Vec<u8>> {
    check_files(files)?;
    let mut directories = BTreeSet::new();
    for path in files.keys() {
        for (end, _) in path.match_indices('/') {
            let parent = &path[..end];
            if files.contains_key(parent) {
                return Err(invalid());
            }
            directories.insert(parent);
        }
    }
    if directories.len() + files.len() + 1 > MAX_ENTRIES {
        return Err(invalid());
    }
    let mut out = Builder::new(Vec::new());
    append(&mut out, "workspace", None, writable)?;
    for dir in directories {
        append(&mut out, &format!("workspace/{dir}"), None, writable)?;
    }
    for (path, content) in files {
        append(
            &mut out,
            &format!("workspace/{path}"),
            Some(content),
            writable,
        )?;
    }
    let bytes = out.into_inner().map_err(|_| invalid())?;
    if bytes.len() > MAX_STREAM {
        return Err(invalid());
    }
    Ok(bytes)
}

/// Refuse image-provided files, links or subdirectories at the exchange path.
pub(super) fn verify_empty(bytes: &[u8]) -> CoreResult<()> {
    let mut archive = Archive::new(bytes);
    let mut entries = archive.entries().map_err(|_| invalid())?;
    let root = entries.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
    if !root.header().entry_type().is_dir()
        || !matches!(root.path_bytes().as_ref(), b"workspace" | b"workspace/")
        || entries.next().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn unpack(bytes: &[u8]) -> CoreResult<TextFiles> {
    if bytes.len() > MAX_STREAM {
        return Err(invalid());
    }
    let mut archive = Archive::new(bytes);
    let mut files = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for entry in archive.entries().map_err(|_| invalid())? {
        let mut entry = entry.map_err(|_| invalid())?;
        let kind = entry.header().entry_type();
        let raw = entry.path_bytes();
        let raw = std::str::from_utf8(&raw).map_err(|_| invalid())?;
        let name = raw.strip_suffix('/').unwrap_or(raw);
        validate_path(name)?;
        if !seen.insert(name.to_owned()) || seen.len() > MAX_ENTRIES {
            return Err(invalid());
        }
        if kind.is_dir() && (name == "workspace" || name.starts_with("workspace/")) {
            continue;
        }
        let path = name
            .strip_prefix("workspace/")
            .ok_or_else(invalid)?
            .to_owned();
        if !kind.is_file() || entry.size() > MAX_FILE as u64 || entry.link_name_bytes().is_some() {
            return Err(invalid());
        }
        let mut content = String::new();
        entry.read_to_string(&mut content).map_err(|_| invalid())?;
        files.insert(path, content);
    }
    check_files(&files)?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_bounded_relative_text_snapshots_and_refuses_links() {
        let files = TextFiles::from([
            ("one/a.txt".into(), "hello".into()),
            ("two/a.txt".into(), "world".into()),
        ]);
        assert_eq!(unpack(&pack(&files, true).unwrap()).unwrap(), files);
        for name in [
            "",
            ".",
            "../p",
            "x/../q",
            "/root",
            "x//y",
            "x/.",
            ".git/config",
            "a:b",
            "dir\\x",
        ] {
            assert!(
                pack(&TextFiles::from([(name.into(), "x".into())]), false).is_err(),
                "{name}"
            );
        }
        assert!(pack(
            &TextFiles::from([("x".into(), "a".repeat(MAX_FILE + 1))]),
            true
        )
        .is_err());
        let mut archive = Builder::new(Vec::new());
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        archive
            .append_link(&mut header, "workspace/link", "/tmp")
            .unwrap();
        assert!(unpack(&archive.into_inner().unwrap()).is_err());
    }
}
