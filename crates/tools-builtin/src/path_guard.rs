//! Strict workspace path containment and atomic `O_NOFOLLOW` file writes.
//!
//! Defends against:
//! - `../` lexical traversal escapes,
//! - Symlink-following reads or writes targeting files outside `workspace_root`,
//! - Partial/corrupted writes via temp-file + rename in the target directory.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agistack_core::fs_port::{FsError, FsResult};
use agistack_core::ports::{CoreError, CoreResult};

pub use crate::workspace_roots::{
    atomic_write_in_roots, canonicalize_workspace_roots, resolve_existing_in_roots,
    resolve_write_in_roots, workspace_root_labels,
};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

pub use agistack_core::fs_port::workspace::lexical_normalize;

/// Resolve an existing path for read operations; canonicalizes symlinks and verifies
/// the final realpath stays strictly within canonical `workspace_root`.
pub fn resolve_existing_in_workspace(workspace_root: &Path, raw: &str) -> CoreResult<PathBuf> {
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| CoreError::Tool(format!("invalid workspace root: {e}")))?;
    let input = Path::new(raw);
    let candidate = if input.is_absolute() {
        lexical_normalize(input)
    } else {
        lexical_normalize(&ws.join(input))
    };
    if !candidate.starts_with(&ws) {
        return Err(CoreError::Tool(format!(
            "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
        )));
    }
    let canon = fs::canonicalize(&candidate)
        .map_err(|e| CoreError::Tool(format!("path not accessible '{raw}': {e}")))?;
    if !canon.starts_with(&ws) {
        return Err(CoreError::Tool(format!(
            "SYMLINK_ESCAPE_DENIED: '{raw}' resolves outside workspace root"
        )));
    }
    Ok(canon)
}

/// Resolve a path for creating/writing a file inside `workspace_root`.
/// Rejects lexical escapes AND refuses to follow symlinks at any existing ancestor
/// or at the target file itself.
pub fn resolve_write_in_workspace(workspace_root: &Path, raw: &str) -> CoreResult<PathBuf> {
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| CoreError::Tool(format!("invalid workspace root: {e}")))?;
    let input = Path::new(raw);
    let candidate = if input.is_absolute() {
        lexical_normalize(input)
    } else {
        lexical_normalize(&ws.join(input))
    };
    if !candidate.starts_with(&ws) {
        return Err(CoreError::Tool(format!(
            "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
        )));
    }

    // Walk up until the nearest existing ancestor (stopping at dangling symlinks via
    // symlink_metadata) and verify its realpath stays in workspace.
    let mut probe = candidate.as_path();
    while !probe.exists() && fs::symlink_metadata(probe).is_err() {
        let Some(parent) = probe.parent() else {
            return Err(CoreError::Tool("invalid target path".into()));
        };
        probe = parent;
    }
    let existing_canon = fs::canonicalize(probe)
        .map_err(|e| CoreError::Tool(format!("failed to verify parent path: {e}")))?;
    if !existing_canon.starts_with(&ws) {
        return Err(CoreError::Tool(format!(
            "SYMLINK_ESCAPE_DENIED: ancestor of '{raw}' escapes workspace root"
        )));
    }

    // Refuse writing directly onto a symlink target.
    if let Ok(meta) = fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            return Err(CoreError::Tool(format!(
                "SYMLINK_WRITE_DENIED: refusing to overwrite symlink '{raw}'"
            )));
        }
    }

    Ok(candidate)
}

/// Atomically write `content` inside `workspace_root` using `O_NOFOLLOW` on Unix
/// and temp-file + rename in the destination directory.
pub fn atomic_write_in_workspace(
    workspace_root: &Path,
    raw: &str,
    content: &[u8],
) -> CoreResult<PathBuf> {
    let target = resolve_write_in_workspace(workspace_root, raw)?;
    let parent = target
        .parent()
        .ok_or_else(|| CoreError::Tool("target path has no parent directory".into()))?;
    fs::create_dir_all(parent)
        .map_err(|e| CoreError::Tool(format!("create parent directories: {e}")))?;

    // Re-verify parent realpath after create_dir_all.
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| CoreError::Tool(format!("canonicalize workspace: {e}")))?;
    let parent_canon = fs::canonicalize(parent)
        .map_err(|e| CoreError::Tool(format!("canonicalize parent: {e}")))?;
    if !parent_canon.starts_with(&ws) {
        return Err(CoreError::Tool(
            "SYMLINK_ESCAPE_DENIED: parent directory escapes workspace".into(),
        ));
    }

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CoreError::Tool("invalid target filename".into()))?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent_canon.join(format!(
        ".agistack-tmp-{}-{}-{}-{}",
        file_name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        seq
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| CoreError::Tool(format!("create temp file: {e}")))?;
    if let Err(err) = file.write_all(content).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Tool(format!("write temp file: {err}")));
    }
    drop(file);

    // Final symlink check on destination before rename.
    let final_dest = parent_canon.join(file_name);
    if let Ok(meta) = fs::symlink_metadata(&final_dest) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmp_path);
            return Err(CoreError::Tool(format!(
                "SYMLINK_WRITE_DENIED: refusing to replace symlink '{raw}'"
            )));
        }
    }

    fs::rename(&tmp_path, &final_dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        CoreError::Tool(format!("atomic rename failed: {e}"))
    })?;

    Ok(final_dest)
}

/// Walk up from `candidate` to the nearest existing filesystem entry (stopping at
/// dangling symlinks via `symlink_metadata` so dangling ancestors are never skipped),
/// canonicalize it, and verify its realpath stays strictly inside `ws_canon`.
/// Returns `(canonical_ancestor, normalized_candidate_rebased_on_canonical_ancestor)`.
pub(crate) fn verify_nearest_existing_ancestor(
    ws_canon: &Path,
    candidate: &Path,
    raw_display: &str,
) -> FsResult<(PathBuf, PathBuf)> {
    let mut probe = candidate;
    while !probe.exists() && fs::symlink_metadata(probe).is_err() {
        let Some(parent) = probe.parent() else {
            return Err(FsError::PathEscape {
                path: raw_display.to_string(),
                message: format!("PATH_ESCAPE_DENIED: invalid target path '{raw_display}'"),
            });
        };
        probe = parent;
    }
    let existing_canon = fs::canonicalize(probe).map_err(|e| FsError::PathEscape {
        path: raw_display.to_string(),
        message: format!(
            "SYMLINK_ESCAPE_DENIED: ancestor of '{raw_display}' cannot be canonicalized: {e}"
        ),
    })?;
    if !existing_canon.starts_with(ws_canon) {
        return Err(FsError::PathEscape {
            path: raw_display.to_string(),
            message: format!(
                "SYMLINK_ESCAPE_DENIED: ancestor of '{raw_display}' escapes workspace root"
            ),
        });
    }
    let rel_suffix = candidate
        .strip_prefix(probe)
        .map_err(|_| FsError::PathEscape {
            path: raw_display.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{raw_display}' escapes workspace root"),
        })?;
    let resolved = existing_canon.join(rel_suffix);
    if !resolved.starts_with(ws_canon) {
        return Err(FsError::PathEscape {
            path: raw_display.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{raw_display}' escapes workspace root"),
        });
    }
    Ok((existing_canon, resolved))
}

/// Resolve `raw` (optionally relative to `cwd`) to `(canonical_ws, canonical_target, display_path)`.
/// Canonicalizes existing targets and nearest existing ancestors for absent targets so all
/// aliases (`./a.txt`, `a.txt`, `sub/../a.txt`, `<ws>/a.txt`) produce one identical `target_key`.
pub fn resolve_canonical_target_in_workspace(
    workspace_root: &Path,
    cwd: Option<&str>,
    raw: &str,
) -> FsResult<(PathBuf, PathBuf, String)> {
    let ws = fs::canonicalize(workspace_root).map_err(|e| FsError::Io {
        path: workspace_root.display().to_string(),
        message: format!("invalid workspace root: {e}"),
    })?;

    // On macOS the configured /var/... grant may resolve to /private/var/....
    // Rebase only its exact lexical prefix, then run canonical containment.
    let absolute_candidate = |path: &Path| {
        let normalized = lexical_normalize(path);
        match normalized.strip_prefix(workspace_root) {
            Ok(relative) if workspace_root.is_absolute() => ws.join(relative),
            _ => normalized,
        }
    };
    let base_canon = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let c_path = Path::new(c);
            let base_cand = if c_path.is_absolute() {
                absolute_candidate(c_path)
            } else {
                lexical_normalize(&ws.join(c_path))
            };
            if !base_cand.starts_with(&ws) {
                return Err(FsError::PathEscape {
                    path: c.to_string(),
                    message: format!("PATH_ESCAPE_DENIED: cwd '{c}' escapes workspace root"),
                });
            }
            let canon = fs::canonicalize(&base_cand).map_err(|e| FsError::NotFound {
                path: c.to_string(),
                message: format!("cwd not accessible '{c}': {e}"),
            })?;
            if !canon.starts_with(&ws) {
                return Err(FsError::PathEscape {
                    path: c.to_string(),
                    message: format!(
                        "SYMLINK_ESCAPE_DENIED: cwd '{c}' resolves outside workspace root"
                    ),
                });
            }
            canon
        }
        None => ws.clone(),
    };

    let input = Path::new(raw);
    let candidate = if input.is_absolute() {
        absolute_candidate(input)
    } else {
        lexical_normalize(&base_canon.join(input))
    };
    if !candidate.starts_with(&ws) {
        return Err(FsError::PathEscape {
            path: raw.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"),
        });
    }

    let display_path = match candidate.strip_prefix(&ws) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        Ok(_) => ".".to_string(),
        Err(_) => raw.to_string(),
    };
    match fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            let is_symlink = meta.file_type().is_symlink();
            let canon = fs::canonicalize(&candidate).map_err(|e| {
                if is_symlink {
                    FsError::PathEscape {
                        path: raw.to_string(),
                        message: format!("SYMLINK_ESCAPE_DENIED: dangling symlink '{raw}': {e}"),
                    }
                } else {
                    FsError::Io {
                        path: raw.to_string(),
                        message: format!("path not accessible '{raw}': {e}"),
                    }
                }
            })?;
            if !canon.starts_with(&ws) {
                return Err(FsError::PathEscape {
                    path: raw.to_string(),
                    message: format!(
                        "SYMLINK_ESCAPE_DENIED: '{raw}' resolves outside workspace root"
                    ),
                });
            }
            Ok((ws, canon, display_path))
        }
        Err(_) => {
            let (_existing_canon, resolved) =
                verify_nearest_existing_ancestor(&ws, &candidate, raw)?;
            Ok((ws, resolved, display_path))
        }
    }
}

/// Atomically write `content` to a pre-resolved canonical destination inside `ws_canon`
/// using `O_NOFOLLOW`, `AtomicU64`-uniquified temp filenames, `sync_all`, and pre-rename
/// symlink verification.
pub fn atomic_write_verified_path(
    ws_canon: &Path,
    final_dest: &Path,
    raw_display: &str,
    content: &[u8],
) -> FsResult<PathBuf> {
    atomic_write_checked(None, ws_canon, final_dest, raw_display, content, || Ok(()))
}

pub(crate) fn atomic_write_checked(
    commit: Option<crate::file_commit::Slot>,
    ws_canon: &Path,
    final_dest: &Path,
    raw_display: &str,
    content: &[u8],
    before_commit: impl FnOnce() -> FsResult<()>,
) -> FsResult<PathBuf> {
    let norm_dest = lexical_normalize(final_dest);
    if !norm_dest.starts_with(ws_canon) {
        return Err(FsError::PathEscape {
            path: raw_display.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{raw_display}' escapes workspace root"),
        });
    }
    let parent = norm_dest.parent().ok_or_else(|| FsError::Io {
        path: raw_display.to_string(),
        message: "target path has no parent directory".into(),
    })?;
    // Verify nearest existing ancestor of `parent` stays inside `ws_canon` BEFORE
    // calling `create_dir_all`, and rebase directory creation onto that canonical ancestor.
    let (_ancestor_canon, safe_parent) =
        verify_nearest_existing_ancestor(ws_canon, parent, raw_display)?;
    fs::create_dir_all(&safe_parent).map_err(|e| FsError::Io {
        path: raw_display.to_string(),
        message: format!("create parent directories: {e}"),
    })?;

    // Post-check after `create_dir_all` to close symlink races.
    let parent_canon = fs::canonicalize(&safe_parent).map_err(|e| FsError::Io {
        path: raw_display.to_string(),
        message: format!("canonicalize parent: {e}"),
    })?;
    if !parent_canon.starts_with(ws_canon) {
        return Err(FsError::PathEscape {
            path: raw_display.to_string(),
            message: "SYMLINK_ESCAPE_DENIED: parent directory escapes workspace".into(),
        });
    }

    let file_name = norm_dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| FsError::Io {
            path: raw_display.to_string(),
            message: "invalid target filename".into(),
        })?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent_canon.join(format!(
        ".agistack-tmp-{}-{}-{}-{}",
        file_name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        seq
    ));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = opts.open(&tmp_path).map_err(|e| FsError::Io {
        path: raw_display.to_string(),
        message: format!("create temp file: {e}"),
    })?;
    if let Err(err) = file.write_all(content).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(FsError::Io {
            path: raw_display.to_string(),
            message: format!("write temp file: {err}"),
        });
    }
    let verified_dest = parent_canon.join(file_name);
    if let Some(slot) = commit {
        if crate::file_commit::prepared(slot, &file, &tmp_path, &verified_dest, content).is_none() {
            let _ = fs::remove_file(&tmp_path);
            return Err(FsError::Io {
                path: raw_display.into(),
                message: "atomic commit not authorized".into(),
            });
        }
    }
    drop(file);

    if let Ok(meta) = fs::symlink_metadata(&verified_dest) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmp_path);
            return Err(FsError::PermissionDenied {
                path: raw_display.to_string(),
                message: format!(
                    "SYMLINK_WRITE_DENIED: refusing to replace symlink '{raw_display}'"
                ),
            });
        }
    }

    if let Err(error) = before_commit() {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    fs::rename(&tmp_path, &verified_dest).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        FsError::Io {
            path: raw_display.to_string(),
            message: format!("atomic rename failed: {e}"),
        }
    })?;

    Ok(verified_dest)
}

/// Re-verify a resolved `FsTarget` inside `spawn_blocking` by canonicalizing the
/// existing target (or nearest existing ancestor when absent) against `ws_canon`.
/// Defeats intermediate symlink swaps that bypass `O_NOFOLLOW` (which only guards
/// the final path component on Unix).
pub(crate) fn verify_target_in_workspace(
    ws: &Path,
    target_key: &str,
    display_path: &str,
    reject_final_symlink: bool,
) -> FsResult<(PathBuf, PathBuf)> {
    let ws_canon = fs::canonicalize(ws).map_err(|e| FsError::Io {
        path: ws.display().to_string(),
        message: format!("invalid workspace root: {e}"),
    })?;
    let candidate = lexical_normalize(Path::new(target_key));
    if !candidate.starts_with(&ws_canon) {
        return Err(FsError::PathEscape {
            path: display_path.to_string(),
            message: format!("PATH_ESCAPE_DENIED: '{display_path}' escapes workspace root"),
        });
    }
    let resolved = match fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            let is_symlink = meta.file_type().is_symlink();
            let canon = fs::canonicalize(&candidate).map_err(|e| {
                if is_symlink {
                    FsError::PathEscape {
                        path: display_path.to_string(),
                        message: format!(
                            "SYMLINK_ESCAPE_DENIED: dangling symlink '{display_path}': {e}"
                        ),
                    }
                } else {
                    FsError::Io {
                        path: display_path.to_string(),
                        message: format!("path not accessible '{display_path}': {e}"),
                    }
                }
            })?;
            if !canon.starts_with(&ws_canon) {
                return Err(FsError::PathEscape {
                    path: display_path.to_string(),
                    message: format!(
                        "SYMLINK_ESCAPE_DENIED: '{display_path}' resolves outside workspace root"
                    ),
                });
            }
            if reject_final_symlink && is_symlink {
                return Err(FsError::PermissionDenied {
                    path: display_path.to_string(),
                    message: format!(
                        "SYMLINK_WRITE_DENIED: refusing to overwrite symlink '{display_path}'"
                    ),
                });
            }
            canon
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let (_ancestor_canon, joined) =
                verify_nearest_existing_ancestor(&ws_canon, &candidate, display_path)?;
            joined
        }
        Err(err) => {
            return Err(FsError::Io {
                path: display_path.to_string(),
                message: format!("filesystem I/O error on '{display_path}': {err}"),
            });
        }
    };
    Ok((ws_canon, resolved))
}

/// Refuse writes/edits/patches onto any symlink target (including `cwd`-scoped
/// intra-workspace symlinks tracked via normalized workspace-relative `display_path`),
/// while rejecting any forged or symlink-escaped parent in `display_path`.
pub(crate) fn reject_symlink_write(
    ws_canon: &Path,
    display_path: &str,
    target_path: &Path,
) -> FsResult<()> {
    if !display_path.is_empty() {
        let raw = Path::new(display_path);
        let raw_cand = if raw.is_absolute() {
            lexical_normalize(raw)
        } else {
            lexical_normalize(&ws_canon.join(raw))
        };
        if !raw_cand.starts_with(ws_canon) {
            return Err(FsError::PathEscape {
                path: display_path.to_string(),
                message: format!("PATH_ESCAPE_DENIED: '{display_path}' escapes workspace root"),
            });
        }
        if let Some(parent) = raw_cand.parent() {
            let _ = verify_nearest_existing_ancestor(ws_canon, parent, display_path)?;
        }
        if let Ok(meta) = fs::symlink_metadata(&raw_cand) {
            if meta.file_type().is_symlink() {
                return Err(FsError::PermissionDenied {
                    path: display_path.to_string(),
                    message: format!(
                        "SYMLINK_WRITE_DENIED: refusing to overwrite symlink '{display_path}'"
                    ),
                });
            }
        }
    }
    if let Ok(meta) = fs::symlink_metadata(target_path) {
        if meta.file_type().is_symlink() {
            return Err(FsError::PermissionDenied {
                path: display_path.to_string(),
                message: format!(
                    "SYMLINK_WRITE_DENIED: refusing to overwrite symlink '{display_path}'"
                ),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_team_blocks_dotdot_and_symlink_escapes_for_reads_and_writes() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        fs::write(&secret, "top-secret").unwrap();

        // 1. Lexical traversal rejected.
        assert!(resolve_existing_in_workspace(ws.path(), "../secret.txt").is_err());
        assert!(atomic_write_in_workspace(ws.path(), "../pwn.txt", b"bad").is_err());

        // 2. Symlink pointing outside workspace rejected for BOTH read and write.
        #[cfg(unix)]
        {
            let link = ws.path().join("sneaky_link");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(resolve_existing_in_workspace(ws.path(), "sneaky_link").is_err());
            assert!(atomic_write_in_workspace(ws.path(), "sneaky_link", b"overwrite").is_err());
            assert_eq!(fs::read_to_string(&secret).unwrap(), "top-secret");
        }

        // 3. Normal atomic write inside workspace succeeds cleanly.
        let written = atomic_write_in_workspace(ws.path(), "nested/ok.txt", b"hello").unwrap();
        assert_eq!(fs::read_to_string(written).unwrap(), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_verified_path_rejects_external_symlink_ancestor_before_create_dir_all() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let ws_canon = fs::canonicalize(ws.path()).unwrap();

        std::os::unix::fs::symlink(outside.path(), ws_canon.join("sub")).unwrap();
        let err = atomic_write_verified_path(
            &ws_canon,
            &ws_canon.join("sub/new_nested/pwn.txt"),
            "sub/new_nested/pwn.txt",
            b"bad",
        )
        .unwrap_err();
        assert!(matches!(err, FsError::PathEscape { .. }));
        assert!(err.to_string().contains("SYMLINK_ESCAPE_DENIED"));
        assert!(
            !outside.path().join("new_nested").exists(),
            "create_dir_all must NEVER run through an external symlink ancestor"
        );

        std::os::unix::fs::symlink(
            outside.path().join("missing"),
            ws_canon.join("dangling_dir"),
        )
        .unwrap();
        let err_dangling = atomic_write_verified_path(
            &ws_canon,
            &ws_canon.join("dangling_dir/nested/pwn.txt"),
            "dangling_dir/nested/pwn.txt",
            b"bad",
        )
        .unwrap_err();
        assert!(matches!(err_dangling, FsError::PathEscape { .. }));
        assert!(!outside.path().join("missing").exists());
    }
    #[test]
    fn multi_root_allows_labeled_and_absolute_paths_while_blocking_outside() {
        let container = tempfile::tempdir().unwrap();
        let primary = container.path().join("frontend");
        let extra = container.path().join("backend");
        let outside = container.path().join("secret-other");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("leak.txt"), "nope").unwrap();

        let roots = vec![primary.clone(), extra.clone()];

        // Write into extra root using `<folder>/rel/path`.
        let written =
            atomic_write_in_roots(&roots, "backend/src/lib.rs", b"pub fn ok() {}").unwrap();
        assert_eq!(fs::read_to_string(&written).unwrap(), "pub fn ok() {}");

        // Read back via folder-prefixed path and via absolute path.
        let resolved_rel = resolve_existing_in_roots(&roots, "backend/src/lib.rs").unwrap();
        assert_eq!(resolved_rel, written.canonicalize().unwrap());
        let resolved_abs = resolve_existing_in_roots(&roots, written.to_str().unwrap()).unwrap();
        assert_eq!(resolved_abs, resolved_rel);

        // Traversal out of extra folder is strictly rejected.
        assert!(resolve_existing_in_roots(&roots, "backend/../secret-other/leak.txt").is_err());
        assert!(
            resolve_existing_in_roots(&roots, outside.join("leak.txt").to_str().unwrap()).is_err()
        );
        assert!(atomic_write_in_roots(&roots, "backend/../secret-other/pwn.txt", b"x").is_err());
    }
}
