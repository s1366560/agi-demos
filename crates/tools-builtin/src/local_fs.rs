//! Non-blocking `tokio::task::spawn_blocking` local filesystem adapter implementing
//! `agistack_core::FileSystemPort` with 64-stripe target locking, single-fd SHA-256
//! `FsVersion` computation, and atomic CAS mutations.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use agistack_core::fs_port::{
    compute_fs_version_from_bytes, format_dir_fs_version, FileSystemPort, FsDirEntry,
    FsEditOutcome, FsEditRequest, FsEntryKind, FsError, FsGrepHit, FsInfo, FsPatchOutcome,
    FsResult, FsTarget, FsVersion, FsVersionHasher, FsWriteIntent, FsWriteOutcome,
};
use async_trait::async_trait;
use regex::Regex;
use walkdir::WalkDir;

use crate::fs_tools::{apply_unified_hunks, MAX_READ_BYTES, MAX_SEARCH_HITS, SKIP_DIRS};
use crate::path_guard::{
    atomic_write_checked, reject_symlink_write, resolve_canonical_target_in_workspace,
    verify_target_in_workspace,
};

const LOCK_STRIPE_COUNT: usize = 64;

/// Hard in-memory ceiling for `read`/`edit`/`patch` file buffers to prevent host OOM.
pub const MAX_IN_MEMORY_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Fixed-size stripe lock pool serializing same-target mutations strictly inside
/// `tokio::task::spawn_blocking` closures (zero lock held across `.await`).
#[derive(Clone)]
pub struct FsLockStripes {
    stripes: Arc<Vec<Mutex<()>>>,
    check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl Default for FsLockStripes {
    fn default() -> Self {
        Self::new()
    }
}

impl FsLockStripes {
    pub fn new() -> Self {
        let stripes = (0..LOCK_STRIPE_COUNT).map(|_| Mutex::new(())).collect();
        Self {
            stripes: Arc::new(stripes),
            check: None,
        }
    }

    pub(crate) fn with_write_check(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.check = Some(check);
        self
    }

    fn authorize(&self, path: &str) -> FsResult<()> {
        if self.check.as_ref().is_some_and(|check| !check()) {
            return Err(FsError::PermissionDenied {
                path: path.into(),
                message: "workspace write authorization expired".into(),
            });
        }
        Ok(())
    }

    fn before_commit(
        &self,
        path: &Path,
        display: &str,
        version: Option<&FsVersion>,
    ) -> FsResult<()> {
        if let Some(version) = version {
            if !stat_and_hash_file(path, display).is_ok_and(|(_, actual)| &actual == version) {
                return Err(FsError::StaleVersion {
                    path: display.into(),
                    message: "file changed during write".into(),
                });
            }
        }
        self.authorize(display)
    }

    pub(crate) fn lock(&self, target_key: &str) -> MutexGuard<'_, ()> {
        let idx = fnv1a_index(target_key.as_bytes());
        match self.stripes[idx].lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

fn fnv1a_index(bytes: &[u8]) -> usize {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    (hash as usize) % LOCK_STRIPE_COUNT
}

/// Workspace-confined local [`FileSystemPort`] implementation offloading all
/// blocking disk I/O to `tokio::task::spawn_blocking`.
#[derive(Clone)]
pub struct LocalFileSystemAdapter {
    workspace_root: PathBuf,
    locks: FsLockStripes,
}

impl LocalFileSystemAdapter {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self::with_locks(workspace_root, FsLockStripes::new())
    }

    pub fn with_locks(workspace_root: impl Into<PathBuf>, locks: FsLockStripes) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            locks,
        }
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }
}

fn open_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

pub(crate) fn extract_file_meta_tuple(meta: &fs::Metadata) -> (u64, u64, u64, u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = meta.dev();
        let ino = meta.ino();
        let secs = meta.mtime().max(0) as u64;
        let nanos = meta.mtime_nsec().clamp(0, 999_999_999) as u32;
        (dev, ino, secs, nanos)
    }
    #[cfg(not(unix))]
    {
        let (secs, nanos) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs(), d.subsec_nanos()))
            .unwrap_or((0, 0));
        (0, 0, secs, nanos)
    }
}

fn stat_and_hash_file(path: &Path, display: &str) -> FsResult<(u64, FsVersion)> {
    let mut file = open_nofollow(path).map_err(|e| map_io_err(e, display))?;
    let meta = file.metadata().map_err(|e| map_io_err(e, display))?;
    if !meta.is_file() {
        return Err(FsError::Io {
            path: display.to_string(),
            message: format!("not a file: {display}"),
        });
    }
    let (dev, ino, secs, nanos) = extract_file_meta_tuple(&meta);
    let mut hasher = FsVersionHasher::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| map_io_err(e, display))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let version = hasher.finish(dev, ino, total, secs, nanos);
    Ok((total, version))
}

fn read_single_fd(path: &Path, display: &str) -> FsResult<(Vec<u8>, FsVersion)> {
    read_single_fd_with_limit(path, display, MAX_IN_MEMORY_FILE_BYTES)
}

pub(crate) fn read_single_fd_with_limit(
    path: &Path,
    display: &str,
    max_bytes: usize,
) -> FsResult<(Vec<u8>, FsVersion)> {
    let mut file = open_nofollow(path).map_err(|e| map_io_err(e, display))?;
    let meta = file.metadata().map_err(|e| map_io_err(e, display))?;
    if !meta.is_file() {
        return Err(FsError::Io {
            path: display.to_string(),
            message: format!("not a file: {display}"),
        });
    }
    if meta.len() > max_bytes as u64 {
        return Err(FsError::Io {
            path: display.to_string(),
            message: format!(
                "FS_FILE_TOO_LARGE: '{display}' ({} bytes) exceeds maximum in-memory read limit ({max_bytes} bytes)",
                meta.len()
            ),
        });
    }
    let initial_cap = usize::try_from(meta.len())
        .unwrap_or(64 * 1024)
        .min(64 * 1024)
        .min(max_bytes);
    let mut bytes = Vec::with_capacity(initial_cap);
    let mut hasher = FsVersionHasher::new();
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| map_io_err(e, display))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes as u64 {
            return Err(FsError::Io {
                path: display.to_string(),
                message: format!(
                    "FS_FILE_TOO_LARGE: '{display}' exceeds maximum in-memory read limit ({max_bytes} bytes)"
                ),
            });
        }
        hasher.update(&buf[..n]);
        bytes.extend_from_slice(&buf[..n]);
    }
    let (dev, ino, secs, nanos) = extract_file_meta_tuple(&meta);
    let version = hasher.finish(dev, ino, total, secs, nanos);
    Ok((bytes, version))
}

fn map_io_err(err: std::io::Error, path: &str) -> FsError {
    match err.kind() {
        ErrorKind::NotFound => FsError::NotFound {
            path: path.to_string(),
            message: format!("path not found '{path}': {err}"),
        },
        ErrorKind::PermissionDenied => FsError::PermissionDenied {
            path: path.to_string(),
            message: format!("permission denied '{path}': {err}"),
        },
        _ => FsError::Io {
            path: path.to_string(),
            message: format!("filesystem I/O error on '{path}': {err}"),
        },
    }
}

fn map_join_err(err: tokio::task::JoinError, path: &str) -> FsError {
    FsError::Io {
        path: path.to_string(),
        message: format!("blocking filesystem task failed: {err}"),
    }
}

#[async_trait]
impl FileSystemPort for LocalFileSystemAdapter {
    async fn resolve(&self, path: &str, cwd: Option<&str>) -> FsResult<FsTarget> {
        let ws = self.workspace_root.clone();
        let raw = path.to_string();
        let cwd_owned = cwd.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let (_ws_canon, canon_target, display_path) =
                resolve_canonical_target_in_workspace(&ws, cwd_owned.as_deref(), &raw)?;
            Ok(FsTarget {
                target_key: canon_target.to_string_lossy().into_owned(),
                display_path,
            })
        })
        .await
        .map_err(|e| map_join_err(e, path))?
    }

    async fn stat(&self, target: &FsTarget) -> FsResult<Option<FsInfo>> {
        let ws = self.workspace_root.clone();
        let target = target.clone();
        let display_for_err = target.display_path.clone();
        tokio::task::spawn_blocking(move || {
            let (_ws_canon, target_path) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, false)?;
            let meta = match fs::symlink_metadata(&target_path) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(map_io_err(e, &target.display_path)),
            };
            let ft = meta.file_type();
            if ft.is_file() {
                let (byte_len, version) = stat_and_hash_file(&target_path, &target.display_path)?;
                Ok(Some(FsInfo {
                    target,
                    kind: FsEntryKind::File,
                    byte_len,
                    version,
                }))
            } else if ft.is_dir() {
                let (dev, ino, secs, nanos) = extract_file_meta_tuple(&meta);
                Ok(Some(FsInfo {
                    target,
                    kind: FsEntryKind::Directory,
                    byte_len: 0,
                    version: format_dir_fs_version(dev, ino, secs, nanos),
                }))
            } else if ft.is_symlink() {
                let (dev, ino, secs, nanos) = extract_file_meta_tuple(&meta);
                Ok(Some(FsInfo {
                    target,
                    kind: FsEntryKind::Symlink,
                    byte_len: meta.len(),
                    version: format_dir_fs_version(dev, ino, secs, nanos),
                }))
            } else {
                let (dev, ino, secs, nanos) = extract_file_meta_tuple(&meta);
                Ok(Some(FsInfo {
                    target,
                    kind: FsEntryKind::Other,
                    byte_len: meta.len(),
                    version: format_dir_fs_version(dev, ino, secs, nanos),
                }))
            }
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn read(&self, target: &FsTarget) -> FsResult<(Vec<u8>, FsVersion)> {
        let ws = self.workspace_root.clone();
        let target = target.clone();
        let display_for_err = target.display_path.clone();
        tokio::task::spawn_blocking(move || {
            let (_ws_canon, target_path) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, false)?;
            read_single_fd(&target_path, &target.display_path)
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn write_atomic(
        &self,
        target: &FsTarget,
        bytes: &[u8],
        intent: FsWriteIntent,
    ) -> FsResult<FsWriteOutcome> {
        let ws = self.workspace_root.clone();
        let locks = self.locks.clone();
        let target = target.clone();
        let data = bytes.to_vec();
        let display_for_err = target.display_path.clone();
        let commit = crate::file_commit::current();
        tokio::task::spawn_blocking(move || {
            let _guard = locks.lock(&target.target_key);
            locks.authorize(&target.display_path)?;
            let (ws_canon, target_path) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, true)?;
            reject_symlink_write(&ws_canon, &target.display_path, &target_path)?;

            let exists = match fs::symlink_metadata(&target_path) {
                Ok(_) => true,
                Err(e) if e.kind() == ErrorKind::NotFound => false,
                Err(e) => return Err(map_io_err(e, &target.display_path)),
            };

            let created = match &intent {
                FsWriteIntent::Unconditional => !exists,
                FsWriteIntent::CreateIfAbsent => {
                    if exists {
                        return Err(FsError::AlreadyExists {
                            path: target.display_path.clone(),
                            message: format!("target '{}' already exists", target.display_path),
                        });
                    }
                    true
                }
                FsWriteIntent::ReplaceIfVersion { version } => {
                    if !exists {
                        return Err(FsError::StaleVersion {
                            path: target.display_path.clone(),
                            message: format!(
                                "'{}' was removed externally since last read",
                                target.display_path
                            ),
                        });
                    }
                    let (_len, current_version) =
                        stat_and_hash_file(&target_path, &target.display_path)?;
                    if &current_version != version {
                        return Err(FsError::StaleVersion {
                            path: target.display_path.clone(),
                            message: format!(
                                "'{}' changed on disk since last read; re-read before overwriting",
                                target.display_path
                            ),
                        });
                    }
                    false
                }
            };

            let dest = atomic_write_checked(
                commit,
                &ws_canon,
                &target_path,
                &target.display_path,
                &data,
                || {
                    let version = match &intent {
                        FsWriteIntent::ReplaceIfVersion { version } => Some(version),
                        FsWriteIntent::CreateIfAbsent
                            if target_path.try_exists().unwrap_or(true) =>
                        {
                            return Err(FsError::AlreadyExists {
                                path: target.display_path.clone(),
                                message: "file appeared during write".into(),
                            });
                        }
                        _ => None,
                    };
                    locks.before_commit(&target_path, &target.display_path, version)
                },
            )?;
            let post_meta = fs::metadata(&dest).map_err(|e| map_io_err(e, &target.display_path))?;
            let (dev, ino, secs, nanos) = extract_file_meta_tuple(&post_meta);
            let new_version = compute_fs_version_from_bytes(dev, ino, secs, nanos, &data);
            let lines_written = String::from_utf8_lossy(&data).lines().count();

            Ok(FsWriteOutcome {
                target: FsTarget {
                    target_key: dest.to_string_lossy().into_owned(),
                    display_path: target.display_path,
                },
                created,
                bytes_written: data.len(),
                lines_written,
                version: new_version,
            })
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn edit(
        &self,
        target: &FsTarget,
        req: &FsEditRequest,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsEditOutcome> {
        if req.old_text.is_empty() {
            return Err(FsError::EditNotFound {
                path: target.display_path.clone(),
                message: "old_text must not be empty".into(),
            });
        }
        let ws = self.workspace_root.clone();
        let locks = self.locks.clone();
        let target = target.clone();
        let req = req.clone();
        let expected = expected_version.cloned();
        let display_for_err = target.display_path.clone();
        let commit = crate::file_commit::current();
        tokio::task::spawn_blocking(move || {
            let _guard = locks.lock(&target.target_key);
            locks.authorize(&target.display_path)?;
            let (ws_canon, target_path) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, true)?;
            reject_symlink_write(&ws_canon, &target.display_path, &target_path)?;

            let (bytes, current_version) = read_single_fd(&target_path, &target.display_path)?;
            if let Some(ref exp) = expected {
                if &current_version != exp {
                    return Err(FsError::StaleVersion {
                        path: target.display_path.clone(),
                        message: format!(
                            "'{}' changed on disk since last read; re-read before editing",
                            target.display_path
                        ),
                    });
                }
            }

            let original = String::from_utf8(bytes).map_err(|e| FsError::Io {
                path: target.display_path.clone(),
                message: format!("file is not valid UTF-8: {e}"),
            })?;
            let count = original.matches(&req.old_text).count();
            if count == 0 {
                return Err(FsError::EditNotFound {
                    path: target.display_path.clone(),
                    message: "old_text not found in file".into(),
                });
            }
            if count > 1 && !req.replace_all {
                return Err(FsError::AmbiguousEdit {
                    path: target.display_path.clone(),
                    message: format!(
                        "old_text matched {count} times; provide more context or set replace_all=true"
                    ),
                });
            }

            let updated = if req.replace_all {
                original.replace(&req.old_text, &req.new_text)
            } else {
                original.replacen(&req.old_text, &req.new_text, 1)
            };
            let dest = atomic_write_checked(commit,
                &ws_canon,
                &target_path,
                &target.display_path,
                updated.as_bytes(),
                || locks.before_commit(&target_path,&target.display_path,Some(&current_version)),
            )?;
            let post_meta = fs::metadata(&dest).map_err(|e| map_io_err(e, &target.display_path))?;
            let (dev, ino, secs, nanos) = extract_file_meta_tuple(&post_meta);
            let new_version =
                compute_fs_version_from_bytes(dev, ino, secs, nanos, updated.as_bytes());

            Ok(FsEditOutcome {
                target: FsTarget {
                    target_key: dest.to_string_lossy().into_owned(),
                    display_path: target.display_path,
                },
                replacements: if req.replace_all { count } else { 1 },
                added_lines: req.new_text.lines().count(),
                removed_lines: req.old_text.lines().count(),
                version: new_version,
            })
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn patch(
        &self,
        target: &FsTarget,
        unified_diff: &str,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsPatchOutcome> {
        let ws = self.workspace_root.clone();
        let locks = self.locks.clone();
        let target = target.clone();
        let diff = unified_diff.to_string();
        let expected = expected_version.cloned();
        let display_for_err = target.display_path.clone();
        let commit = crate::file_commit::current();
        tokio::task::spawn_blocking(move || {
            let _guard = locks.lock(&target.target_key);
            locks.authorize(&target.display_path)?;
            let (ws_canon, target_path) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, true)?;
            reject_symlink_write(&ws_canon, &target.display_path, &target_path)?;

            let (bytes, current_version) = read_single_fd(&target_path, &target.display_path)?;
            if let Some(ref exp) = expected {
                if &current_version != exp {
                    return Err(FsError::StaleVersion {
                        path: target.display_path.clone(),
                        message: format!(
                            "'{}' changed on disk since last read; re-read before patching",
                            target.display_path
                        ),
                    });
                }
            }

            let original = String::from_utf8(bytes).map_err(|e| FsError::Io {
                path: target.display_path.clone(),
                message: format!("file is not valid UTF-8: {e}"),
            })?;
            let trailing_newline = original.ends_with('\n');
            let orig_lines: Vec<&str> = original.lines().collect();
            let (patched_lines, added, removed) =
                apply_unified_hunks(&orig_lines, &diff).map_err(|e| FsError::PatchMismatch {
                    path: target.display_path.clone(),
                    message: e.to_string(),
                })?;
            let mut rendered = patched_lines.join("\n");
            if trailing_newline && !rendered.is_empty() {
                rendered.push('\n');
            }

            let dest = atomic_write_checked(
                commit,
                &ws_canon,
                &target_path,
                &target.display_path,
                rendered.as_bytes(),
                || locks.before_commit(&target_path, &target.display_path, Some(&current_version)),
            )?;
            let post_meta = fs::metadata(&dest).map_err(|e| map_io_err(e, &target.display_path))?;
            let (dev, ino, secs, nanos) = extract_file_meta_tuple(&post_meta);
            let new_version =
                compute_fs_version_from_bytes(dev, ino, secs, nanos, rendered.as_bytes());

            Ok(FsPatchOutcome {
                target: FsTarget {
                    target_key: dest.to_string_lossy().into_owned(),
                    display_path: target.display_path,
                },
                added_lines: added,
                removed_lines: removed,
                total_lines: patched_lines.len(),
                version: new_version,
            })
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn list(&self, target: &FsTarget, max_depth: usize) -> FsResult<Vec<FsDirEntry>> {
        let ws = self.workspace_root.clone();
        let target = target.clone();
        let display_for_err = target.display_path.clone();
        tokio::task::spawn_blocking(move || {
            let (ws_canon, root) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, false)?;
            if !root.exists() {
                return Err(FsError::NotFound {
                    path: target.display_path.clone(),
                    message: format!("path not found '{}'", target.display_path),
                });
            }
            let mut entries = Vec::new();
            for entry in WalkDir::new(&root)
                .min_depth(1)
                .max_depth(max_depth.clamp(1, 6))
                .into_iter()
                .filter_entry(|e| {
                    e.file_name()
                        .to_str()
                        .is_none_or(|name| !SKIP_DIRS.contains(&name))
                })
                .flatten()
            {
                if entries.len() >= MAX_SEARCH_HITS {
                    break;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&ws_canon)
                    .unwrap_or(entry.path())
                    .display()
                    .to_string();
                entries.push(FsDirEntry {
                    path: rel,
                    is_dir: entry.file_type().is_dir(),
                });
            }
            Ok(entries)
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }

    async fn glob(&self, pattern: &str, cwd: Option<&str>) -> FsResult<Vec<String>> {
        let ws = self.workspace_root.clone();
        let pattern_str = pattern.to_string();
        let cwd_owned = cwd.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            if pattern_str.contains("..") || Path::new(&pattern_str).is_absolute() {
                return Err(FsError::PathEscape {
                    path: pattern_str.clone(),
                    message: "PATH_ESCAPE_DENIED: glob pattern must stay relative inside workspace"
                        .into(),
                });
            }
            let (ws_canon, search_root, _) = match cwd_owned.as_deref() {
                Some(c) => resolve_canonical_target_in_workspace(&ws, None, c)?,
                None => {
                    let canon = fs::canonicalize(&ws).map_err(|e| FsError::Io {
                        path: ws.display().to_string(),
                        message: e.to_string(),
                    })?;
                    (canon.clone(), canon, ".".to_string())
                }
            };
            let matcher = glob::Pattern::new(&pattern_str).map_err(|e| FsError::Io {
                path: pattern_str.clone(),
                message: format!("invalid glob pattern: {e}"),
            })?;
            let mut matches = Vec::new();
            for entry in WalkDir::new(&search_root)
                .into_iter()
                .filter_entry(|e| {
                    e.file_name()
                        .to_str()
                        .is_none_or(|name| !SKIP_DIRS.contains(&name))
                })
                .flatten()
            {
                if matches.len() >= MAX_SEARCH_HITS {
                    break;
                }
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel) = entry.path().strip_prefix(&ws_canon) else {
                    continue;
                };
                let rel_str = rel.to_string_lossy();
                if matcher.matches(&rel_str) {
                    matches.push(rel_str.into_owned());
                }
            }
            matches.sort();
            Ok(matches)
        })
        .await
        .map_err(|e| map_join_err(e, pattern))?
    }

    async fn grep(
        &self,
        pattern: &str,
        target: &FsTarget,
        max_matches: usize,
    ) -> FsResult<Vec<FsGrepHit>> {
        let ws = self.workspace_root.clone();
        let target = target.clone();
        let pattern_str = pattern.to_string();
        let display_for_err = target.display_path.clone();
        tokio::task::spawn_blocking(move || {
            let regex = Regex::new(&pattern_str).map_err(|e| FsError::Io {
                path: pattern_str.clone(),
                message: format!("invalid regex pattern: {e}"),
            })?;
            let (ws_canon, search_root) =
                verify_target_in_workspace(&ws, &target.target_key, &target.display_path, false)?;
            if !search_root.exists() {
                return Err(FsError::NotFound {
                    path: target.display_path.clone(),
                    message: format!("path not found '{}'", target.display_path),
                });
            }
            let cap = max_matches.clamp(1, MAX_SEARCH_HITS);
            let mut hits = Vec::new();
            for entry in WalkDir::new(&search_root)
                .into_iter()
                .filter_entry(|e| {
                    e.file_name()
                        .to_str()
                        .is_none_or(|name| !SKIP_DIRS.contains(&name))
                })
                .flatten()
            {
                if hits.len() >= cap {
                    break;
                }
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.len() > MAX_READ_BYTES as u64 {
                    continue;
                }
                let Ok(text) = fs::read_to_string(entry.path()) else {
                    continue;
                };
                let rel = entry
                    .path()
                    .strip_prefix(&ws_canon)
                    .unwrap_or(entry.path())
                    .display()
                    .to_string();
                for (idx, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        hits.push(FsGrepHit {
                            path: rel.clone(),
                            line: idx + 1,
                            text: line.chars().take(300).collect(),
                        });
                        if hits.len() >= cap {
                            break;
                        }
                    }
                }
            }
            Ok(hits)
        })
        .await
        .map_err(|e| map_join_err(e, &display_for_err))?
    }
}

#[cfg(test)]
#[path = "local_fs_tests.rs"]
mod tests;
