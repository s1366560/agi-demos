//! Deterministic USTAR/PAX with one gzip member and a bounded, strict reader.
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::{bufread::GzDecoder, Compression, GzBuilder};
use tar::{Archive, Builder, EntryType, Header};

use super::{err, Files, CHECKSUMS, MANIFEST, SIGNATURE};
use crate::archive::{
    sanitize_archive_rel_path, BoundedReader, ExtractBudget, MAX_ARCHIVE_TOTAL_BYTES,
    MAX_TAR_STREAM_BYTES,
};

fn safe_path(name: &str) -> Result<(), String> {
    let clean = sanitize_archive_rel_path(name)?.ok_or("empty package path")?;
    if name.len() > 4096
        || name.chars().any(char::is_control)
        || name.split('/').any(|part| {
            let lower = part.to_ascii_lowercase();
            part.is_empty()
                || matches!(lower.as_str(), ".git" | "node_modules" | "target" | ".env")
                || lower.starts_with(".env.")
                || lower.ends_with(".key")
                || lower.ends_with(".pem")
                || part == "."
                || part == ".."
                || part.ends_with([' ', '.'])
                || part.contains(':')
        })
        || clean.to_str().is_none()
    {
        return Err("invalid package path".into());
    }
    let root = name.split('/').next().unwrap_or_default();
    if !(matches!(
        name,
        MANIFEST | CHECKSUMS | SIGNATURE | "README.md" | "LICENSE" | "icon.svg"
    ) || matches!(
        root,
        "backend" | "ui" | "skills" | "rules" | "workflows" | "locale" | "docs"
    )) {
        return Err(format!("unexpected package entry '{name}'"));
    }
    Ok(())
}

pub(crate) fn read_file(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let stat = fs::symlink_metadata(path).map_err(err)?;
    if !stat.is_file() || stat.len() > cap {
        return Err("package file is not a bounded regular file".into());
    }
    let file = File::open(path).map_err(err)?;
    let opened = file.metadata().map_err(err)?;
    if !opened.is_file() || opened.len() > cap {
        return Err("package file changed during open".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if (stat.dev(), stat.ino()) != (opened.dev(), opened.ino()) {
            return Err("package file changed during open".into());
        }
    }
    let mut bytes = Vec::new();
    BoundedReader::new(file, cap)
        .read_to_end(&mut bytes)
        .map_err(err)?;
    Ok(bytes)
}

pub(super) fn read_dir(root: &Path) -> Result<Files, String> {
    fn walk(
        root: &Path,
        dir: &Path,
        files: &mut Files,
        budget: &mut ExtractBudget,
    ) -> Result<(), String> {
        if !fs::symlink_metadata(dir).map_err(err)?.is_dir() {
            return Err("invalid package directory".into());
        }
        for item in fs::read_dir(dir).map_err(err)? {
            let path = item.map_err(err)?.path();
            let name = path
                .strip_prefix(root)
                .map_err(err)?
                .to_str()
                .ok_or("non-UTF-8 package path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            safe_path(&name)?;
            let stat = fs::symlink_metadata(&path).map_err(err)?;
            if stat.is_dir() {
                budget.reserve_dir()?;
                walk(root, &path, files, budget)?;
            } else {
                let bytes = read_file(&path, budget.reserve_file(Some(stat.len()))?)?;
                budget.commit_bytes(bytes.len() as u64)?;
                files.insert(name, bytes);
            }
        }
        Ok(())
    }
    let mut files = Files::new();
    walk(root, root, &mut files, &mut ExtractBudget::default())?;
    Ok(files)
}

fn header(path: &str, size: usize, kind: EntryType) -> io::Result<Header> {
    let mut h = Header::new_ustar();
    h.set_path(path)?;
    h.set_size(size as u64);
    h.set_mode(0o644);
    h.set_entry_type(kind);
    h.set_uid(0);
    h.set_gid(0);
    h.set_mtime(0);
    h.set_cksum();
    Ok(h)
}

fn write_tar<W: Write>(files: &Files, output: W) -> io::Result<W> {
    let mut archive = Builder::new(output);
    for (name, bytes) in files {
        let h = match header(name, bytes.len(), EntryType::Regular) {
            Ok(h) => h,
            Err(_) => {
                let body = format!(" path={name}\n");
                let mut len = body.len() + 1;
                while len != body.len() + len.to_string().len() {
                    len = body.len() + len.to_string().len();
                }
                let record = format!("{len}{body}");
                archive.append(
                    &header("PaxHeader", len, EntryType::XHeader)?,
                    record.as_bytes(),
                )?;
                header("PaxFile", bytes.len(), EntryType::Regular)?
            }
        };
        archive.append(&h, bytes.as_slice())?;
    }
    archive.into_inner()
}

pub(super) fn encode(files: &Files) -> Result<Vec<u8>, String> {
    check_sizes(files)?;
    let gzip = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    let bytes = write_tar(files, gzip).map_err(err)?.finish().map_err(err)?;
    if bytes.len() as u64 > MAX_ARCHIVE_TOTAL_BYTES {
        return Err("compressed package too large".into());
    }
    Ok(bytes)
}

fn check_sizes(files: &Files) -> Result<(), String> {
    let mut budget = ExtractBudget::default();
    let mut dirs = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut stream_size = 1024u64;
    for (name, bytes) in files {
        safe_path(name)?;
        if !names.insert(name.to_lowercase()) || dirs.contains(name.as_str()) {
            return Err("conflicting package paths".into());
        }
        for (i, _) in name.match_indices('/') {
            let parent = &name[..i];
            if names.contains(&parent.to_lowercase()) {
                return Err("file conflicts with directory".into());
            }
            if dirs.insert(parent) {
                budget.reserve_dir()?;
            }
        }
        let len = bytes.len() as u64;
        budget.reserve_file(Some(len))?;
        budget.commit_bytes(len)?;
        stream_size += 512 + len.next_multiple_of(512);
        if header(name, bytes.len(), EntryType::Regular).is_err() {
            stream_size += 512 + ((name.len() as u64) + 12).next_multiple_of(512);
        }
    }
    if stream_size > MAX_TAR_STREAM_BYTES {
        return Err("uncompressed package too large".into());
    }
    Ok(())
}

// Compare against the deterministic TAR stream without allocating another 68 MiB.
struct Exact<'a>(&'a [u8]);
impl Write for Exact<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(bytes)
            .ok_or_else(|| io::Error::other("non-canonical package archive"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Files, String> {
    if bytes.len() < 18
        || bytes.len() as u64 > MAX_ARCHIVE_TOTAL_BYTES
        || bytes[..8] != [31, 139, 8, 0, 0, 0, 0, 0]
        || bytes[9] != 255
    {
        return Err("invalid package gzip header or size".into());
    }
    let mut gzip = GzDecoder::new(bytes);
    let mut stream = Vec::new();
    BoundedReader::new(&mut gzip, MAX_TAR_STREAM_BYTES)
        .read_to_end(&mut stream)
        .map_err(err)?;
    if !gzip.into_inner().is_empty() {
        return Err("unexpected trailing package bytes".into());
    }
    let mut files = Files::new();
    let mut budget = ExtractBudget::default();
    for item in Archive::new(stream.as_slice()).entries().map_err(err)? {
        let entry = item.map_err(err)?;
        if entry.header().entry_type() != EntryType::Regular {
            return Err("only regular package entries are allowed".into());
        }
        let name = String::from_utf8(entry.path_bytes().into_owned()).map_err(err)?;
        safe_path(&name)?;
        let size = entry.size();
        let limit = budget.reserve_file(Some(size))?;
        let mut data = Vec::new();
        BoundedReader::new(entry, limit)
            .read_to_end(&mut data)
            .map_err(err)?;
        budget.commit_bytes(data.len() as u64)?;
        if data.len() as u64 != size || files.insert(name, data).is_some() {
            return Err("duplicate or truncated package file".into());
        }
    }
    check_sizes(&files)?;
    if !write_tar(&files, Exact(&stream)).map_err(err)?.0.is_empty() {
        return Err("trailing TAR content".into());
    }
    Ok(files)
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(err)?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| {
            drop(file);
            fs::rename(&tmp, path)
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(err)
}

pub(super) fn materialize(files: &Files, stage: &Path) -> Result<(), String> {
    check_sizes(files)?;
    if stage.try_exists().map_err(err)? {
        if !fs::symlink_metadata(stage).map_err(err)?.is_dir()
            || fs::read_dir(stage).map_err(err)?.next().is_some()
        {
            return Err("package staging directory must be empty".into());
        }
    } else {
        if let Some(parent) = stage.parent() {
            fs::create_dir_all(parent).map_err(err)?;
        }
        #[cfg(unix)]
        let mut directory = fs::DirBuilder::new();
        #[cfg(not(unix))]
        let directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(stage).map_err(err)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stage, fs::Permissions::from_mode(0o700)).map_err(err)?;
    }
    for (name, data) in files {
        let file = crate::archive::ensure_safe_parent_dirs(stage, Path::new(name))?;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(file)
            .and_then(|mut f| f.write_all(data))
            .map_err(err)?;
    }
    Ok(())
}
