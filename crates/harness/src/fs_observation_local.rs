//! Local-disk filesystem helpers for [`super::FsObservationPolicy`].
//!
//! All functions here perform synchronous filesystem syscalls and MUST ONLY be
//! invoked inside `tokio::task::spawn_blocking` (or synchronous unit tests).

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use agistack_core::agent::tool_pipeline::PreToolDecision;
use agistack_core::fs_port::{
    format_dir_fs_version, FsEntryKind, FsError, FsInfo, FsResult, FsTarget, FsVersionHasher,
};

pub(super) fn normalize_alias_key(raw: &str) -> String {
    lexical_normalize(Path::new(raw))
        .to_string_lossy()
        .into_owned()
}

pub(super) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// Inspect whether `raw_path` inside an ALREADY-AUTHORIZED canonical workspace root
/// `canon_ws` refers lexically to an **intra-workspace symlink** (e.g. `link.txt -> real.txt`
/// or `sub/../link.txt -> real.txt`).
///
/// Runs strictly inside `tokio::task::spawn_blocking` and strictly AFTER workspace root
/// authorization:
/// - Lexical escapes (`../outside`) -> `None` (downstream returns `FS_PATH_ESCAPE` / `PATH_ESCAPE_DENIED`).
/// - Dangling symlinks (`dangling.txt -> missing`) -> `None` (downstream returns `FS_PATH_ESCAPE` / `SYMLINK_ESCAPE_DENIED`).
/// - External symlinks (`esc.txt -> /etc/hostname`) -> `None` (downstream returns `FS_PATH_ESCAPE` / `SYMLINK_ESCAPE_DENIED`).
/// - Intra-workspace symlinks (`link.txt -> real.txt`, even when unread!) -> `Some(PreToolDecision::Deny { code: "FS_PERMISSION_DENIED", reason: "SYMLINK_WRITE_DENIED: ..." })`.
pub(super) async fn check_intra_workspace_symlink(
    canon_ws: PathBuf,
    raw_path: String,
) -> Option<PreToolDecision> {
    tokio::task::spawn_blocking(move || {
        let input = Path::new(&raw_path);
        let candidate = if input.is_absolute() {
            lexical_normalize(input)
        } else {
            lexical_normalize(&canon_ws.join(input))
        };
        if !candidate.starts_with(&canon_ws) {
            return None;
        }
        let Ok(meta) = fs::symlink_metadata(&candidate) else {
            return None;
        };
        if !meta.file_type().is_symlink() {
            return None;
        }
        // Only classify as SYMLINK_WRITE_DENIED when the symlink resolves cleanly inside canon_ws;
        // dangling or external symlinks fall through so downstream returns SYMLINK_ESCAPE_DENIED.
        match fs::canonicalize(&candidate) {
            Ok(target_canon) if target_canon.starts_with(&canon_ws) => {
                Some(PreToolDecision::Deny {
                    code: "FS_PERMISSION_DENIED".into(),
                    reason: format!(
                        "SYMLINK_WRITE_DENIED: refusing to overwrite symlink '{raw_path}'"
                    ),
                })
            }
            _ => None,
        }
    })
    .await
    .ok()
    .flatten()
}

pub(super) fn local_resolve_target(workspace_root: &Path, raw: &str) -> FsResult<FsTarget> {
    let ws = fs::canonicalize(workspace_root).map_err(|e| FsError::Io {
        path: workspace_root.display().to_string(),
        message: format!("invalid workspace root: {e}"),
    })?;
    let input = Path::new(raw);
    let candidate = if input.is_absolute() {
        lexical_normalize(input)
    } else {
        lexical_normalize(&ws.join(input))
    };
    if !candidate.starts_with(&ws) {
        return Err(FsError::PathEscape {
            path: raw.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"),
        });
    }
    let resolved = match fs::symlink_metadata(&candidate) {
        Ok(_) => {
            let canon = fs::canonicalize(&candidate).map_err(|e| FsError::PathEscape {
                path: raw.to_string(),
                message: format!("SYMLINK_ESCAPE_DENIED: '{raw}': {e}"),
            })?;
            if !canon.starts_with(&ws) {
                return Err(FsError::PathEscape {
                    path: raw.to_string(),
                    message: format!("SYMLINK_ESCAPE_DENIED: '{raw}' resolves outside workspace"),
                });
            }
            canon
        }
        Err(_) => {
            let mut probe = candidate.as_path();
            while !probe.exists() && fs::symlink_metadata(probe).is_err() {
                let Some(parent) = probe.parent() else {
                    return Err(FsError::PathEscape {
                        path: raw.to_string(),
                        message: format!("PATH_ESCAPE_DENIED: invalid target '{raw}'"),
                    });
                };
                probe = parent;
            }
            let existing_canon = fs::canonicalize(probe).map_err(|e| FsError::PathEscape {
                path: raw.to_string(),
                message: format!("SYMLINK_ESCAPE_DENIED: ancestor of '{raw}': {e}"),
            })?;
            if !existing_canon.starts_with(&ws) {
                return Err(FsError::PathEscape {
                    path: raw.to_string(),
                    message: format!(
                        "SYMLINK_ESCAPE_DENIED: ancestor of '{raw}' escapes workspace"
                    ),
                });
            }
            let suffix = candidate
                .strip_prefix(probe)
                .map_err(|_| FsError::PathEscape {
                    path: raw.to_string(),
                    message: format!("PATH_ESCAPE_DENIED: '{raw}' escapes workspace"),
                })?;
            existing_canon.join(suffix)
        }
    };
    Ok(FsTarget {
        target_key: resolved.to_string_lossy().into_owned(),
        display_path: raw.to_string(),
    })
}

pub(super) fn local_stat_target(target: &FsTarget) -> FsResult<Option<FsInfo>> {
    let path = Path::new(&target.target_key);
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(FsError::Io {
                path: target.display_path.clone(),
                message: e.to_string(),
            })
        }
    };
    let (dev, ino, secs, nanos) = extract_meta_tuple(&meta);
    if meta.file_type().is_file() {
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file: File = opts.open(path).map_err(|e| FsError::Io {
            path: target.display_path.clone(),
            message: e.to_string(),
        })?;
        let fmeta = file.metadata().map_err(|e| FsError::Io {
            path: target.display_path.clone(),
            message: e.to_string(),
        })?;
        let (fdev, fino, fsecs, fnanos) = extract_meta_tuple(&fmeta);
        let mut hasher = FsVersionHasher::new();
        let mut buf = [0u8; 8192];
        let mut total = 0u64;
        loop {
            let n = file.read(&mut buf).map_err(|e| FsError::Io {
                path: target.display_path.clone(),
                message: e.to_string(),
            })?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        let version = hasher.finish(fdev, fino, total, fsecs, fnanos);
        Ok(Some(FsInfo {
            target: target.clone(),
            kind: FsEntryKind::File,
            byte_len: total,
            version,
        }))
    } else {
        Ok(Some(FsInfo {
            target: target.clone(),
            kind: if meta.file_type().is_dir() {
                FsEntryKind::Directory
            } else if meta.file_type().is_symlink() {
                FsEntryKind::Symlink
            } else {
                FsEntryKind::Other
            },
            byte_len: meta.len(),
            version: format_dir_fs_version(dev, ino, secs, nanos),
        }))
    }
}

pub(super) fn extract_meta_tuple(meta: &fs::Metadata) -> (u64, u64, u64, u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            meta.dev(),
            meta.ino(),
            meta.mtime().max(0) as u64,
            meta.mtime_nsec().clamp(0, 999_999_999) as u32,
        )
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
