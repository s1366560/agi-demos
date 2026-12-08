//! Strict workspace path containment and atomic `O_NOFOLLOW` file writes.
//!
//! Defends against:
//! - `../` lexical traversal escapes,
//! - Symlink-following reads or writes targeting files outside `workspace_root`,
//! - Partial/corrupted writes via temp-file + rename in the target directory.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use agistack_core::ports::{CoreError, CoreResult};

/// Normalize a path lexically without hitting the filesystem (resolves `.` and `..`).
pub fn lexical_normalize(path: &Path) -> PathBuf {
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

    // Walk up until the nearest existing ancestor and verify its realpath stays in workspace.
    let mut probe = candidate.as_path();
    while !probe.exists() {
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
    let tmp_path = parent_canon.join(format!(
        ".agistack-tmp-{}-{}-{}",
        file_name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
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
}
