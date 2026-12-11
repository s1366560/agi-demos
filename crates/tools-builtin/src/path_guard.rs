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

/// Assign deterministic unique display labels to workspace roots (basename, or
/// `name (parent)` when multiple roots share a basename).
pub fn workspace_root_labels(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut base_counts = std::collections::HashMap::<String, usize>::new();
    let bases: Vec<String> = roots
        .iter()
        .map(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace")
                .to_string()
        })
        .collect();
    for b in &bases {
        *base_counts.entry(b.clone()).or_insert(0) += 1;
    }

    let mut used = std::collections::HashSet::<String>::new();
    let mut out = Vec::with_capacity(roots.len());
    for (idx, (root, base)) in roots.iter().zip(bases).enumerate() {
        let mut label = if base_counts.get(&base).copied().unwrap_or(0) > 1 {
            if let Some(parent_name) = root
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
            {
                format!("{base} ({parent_name})")
            } else {
                format!("{base}-{}", idx + 1)
            }
        } else {
            base.clone()
        };
        if !used.insert(label.clone()) {
            let mut n = 2usize;
            while !used.insert(format!("{label}-{n}")) {
                n += 1;
            }
            label = format!("{label}-{n}");
        }
        out.push((label, root.clone()));
    }
    out
}

/// Canonicalize and deduplicate a list of workspace roots.
pub fn canonicalize_workspace_roots(roots: &[PathBuf]) -> CoreResult<Vec<(String, PathBuf)>> {
    let mut canon_roots = Vec::new();
    for root in roots {
        if let Ok(c) = fs::canonicalize(root) {
            if !canon_roots.contains(&c) {
                canon_roots.push(c);
            }
        }
    }
    if canon_roots.is_empty() {
        if let Some(first) = roots.first() {
            let err = fs::canonicalize(first).unwrap_err();
            return Err(CoreError::Tool(format!("invalid workspace root: {err}")));
        }
        return Err(CoreError::Tool("no workspace roots configured".into()));
    }
    Ok(workspace_root_labels(&canon_roots))
}

fn match_labeled_prefix<'a>(
    labeled_roots: &'a [(String, PathBuf)],
    raw: &'a str,
) -> Option<(&'a PathBuf, &'a str)> {
    let trimmed = raw.trim_start_matches("./");
    for (label, root) in labeled_roots {
        if trimmed == label {
            return Some((root, "."));
        }
        if let Some(rest) = trimmed
            .strip_prefix(label.as_str())
            .and_then(|r| r.strip_prefix('/').or_else(|| r.strip_prefix('\\')))
        {
            return Some((root, if rest.is_empty() { "." } else { rest }));
        }
    }
    None
}

fn find_containing_root<'a>(
    labeled_roots: &'a [(String, PathBuf)],
    candidate: &Path,
) -> Option<&'a PathBuf> {
    labeled_roots
        .iter()
        .filter(|(_, root)| candidate.starts_with(root))
        .max_by_key(|(_, root)| root.as_os_str().len())
        .map(|(_, root)| root)
}

/// Resolve an existing path for read operations across one or more workspace roots;
/// canonicalizes symlinks and verifies the final realpath stays strictly within a mounted root.
pub fn resolve_existing_in_roots(roots: &[PathBuf], raw: &str) -> CoreResult<PathBuf> {
    let labeled = canonicalize_workspace_roots(roots)?;
    let primary = &labeled[0].1;
    let input = Path::new(raw);

    let (matched_root, candidate) = if input.is_absolute() {
        let cand = lexical_normalize(input);
        let Some(root) = find_containing_root(&labeled, &cand) else {
            return Err(CoreError::Tool(format!(
                "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
            )));
        };
        (root.clone(), cand)
    } else {
        let primary_cand = lexical_normalize(&primary.join(input));
        if primary_cand.starts_with(primary) && primary_cand.exists() {
            (primary.clone(), primary_cand)
        } else if labeled.len() > 1 {
            if let Some((root, rest)) = match_labeled_prefix(&labeled, raw) {
                let cand = lexical_normalize(&root.join(rest));
                if !cand.starts_with(root) {
                    return Err(CoreError::Tool(format!(
                        "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                    )));
                }
                (root.clone(), cand)
            } else {
                if !primary_cand.starts_with(primary) {
                    return Err(CoreError::Tool(format!(
                        "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                    )));
                }
                (primary.clone(), primary_cand)
            }
        } else {
            if !primary_cand.starts_with(primary) {
                return Err(CoreError::Tool(format!(
                    "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                )));
            }
            (primary.clone(), primary_cand)
        }
    };

    let canon = fs::canonicalize(&candidate)
        .map_err(|e| CoreError::Tool(format!("path not accessible '{raw}': {e}")))?;
    if !canon.starts_with(&matched_root) {
        return Err(CoreError::Tool(format!(
            "SYMLINK_ESCAPE_DENIED: '{raw}' resolves outside workspace root"
        )));
    }
    Ok(canon)
}

/// Resolve an existing path for read operations; canonicalizes symlinks and verifies
/// the final realpath stays strictly within canonical `workspace_root`.
pub fn resolve_existing_in_workspace(workspace_root: &Path, raw: &str) -> CoreResult<PathBuf> {
    resolve_existing_in_roots(&[workspace_root.to_path_buf()], raw)
}

/// Resolve a path for creating/writing a file inside any mounted workspace root.
/// Returns `(matched_root_canon, target_path)`.
pub fn resolve_write_in_roots(roots: &[PathBuf], raw: &str) -> CoreResult<(PathBuf, PathBuf)> {
    let labeled = canonicalize_workspace_roots(roots)?;
    let primary = &labeled[0].1;
    let input = Path::new(raw);

    let (matched_root, candidate) = if input.is_absolute() {
        let cand = lexical_normalize(input);
        let Some(root) = find_containing_root(&labeled, &cand) else {
            return Err(CoreError::Tool(format!(
                "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
            )));
        };
        (root.clone(), cand)
    } else if labeled.len() > 1 {
        if let Some((root, rest)) = match_labeled_prefix(&labeled, raw) {
            let is_extra = root != primary;
            let first_seg = raw
                .trim_start_matches("./")
                .split(['/', '\\'])
                .next()
                .unwrap_or("");
            let primary_has_same_dir = is_extra && primary.join(first_seg).exists();
            if !primary_has_same_dir {
                let cand = lexical_normalize(&root.join(rest));
                if !cand.starts_with(root) {
                    return Err(CoreError::Tool(format!(
                        "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                    )));
                }
                (root.clone(), cand)
            } else {
                let cand = lexical_normalize(&primary.join(input));
                if !cand.starts_with(primary) {
                    return Err(CoreError::Tool(format!(
                        "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                    )));
                }
                (primary.clone(), cand)
            }
        } else {
            let cand = lexical_normalize(&primary.join(input));
            if !cand.starts_with(primary) {
                return Err(CoreError::Tool(format!(
                    "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
                )));
            }
            (primary.clone(), cand)
        }
    } else {
        let cand = lexical_normalize(&primary.join(input));
        if !cand.starts_with(primary) {
            return Err(CoreError::Tool(format!(
                "PATH_ESCAPE_DENIED: '{raw}' escapes workspace root"
            )));
        }
        (primary.clone(), cand)
    };

    // Walk up until the nearest existing ancestor and verify its realpath stays in matched_root.
    let mut probe = candidate.as_path();
    while !probe.exists() {
        let Some(parent) = probe.parent() else {
            return Err(CoreError::Tool("invalid target path".into()));
        };
        probe = parent;
    }
    let existing_canon = fs::canonicalize(probe)
        .map_err(|e| CoreError::Tool(format!("failed to verify parent path: {e}")))?;
    if !existing_canon.starts_with(&matched_root) {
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

    Ok((matched_root, candidate))
}

/// Resolve a path for creating/writing a file inside `workspace_root`.
/// Rejects lexical escapes AND refuses to follow symlinks at any existing ancestor
/// or at the target file itself.
pub fn resolve_write_in_workspace(workspace_root: &Path, raw: &str) -> CoreResult<PathBuf> {
    resolve_write_in_roots(&[workspace_root.to_path_buf()], raw).map(|(_, target)| target)
}

/// Atomically write `content` inside one of `roots` using `O_NOFOLLOW` on Unix
/// and temp-file + rename in the destination directory.
pub fn atomic_write_in_roots(roots: &[PathBuf], raw: &str, content: &[u8]) -> CoreResult<PathBuf> {
    let (matched_root, target) = resolve_write_in_roots(roots, raw)?;
    let parent = target
        .parent()
        .ok_or_else(|| CoreError::Tool("target path has no parent directory".into()))?;
    fs::create_dir_all(parent)
        .map_err(|e| CoreError::Tool(format!("create parent directories: {e}")))?;

    // Re-verify parent realpath after create_dir_all.
    let parent_canon = fs::canonicalize(parent)
        .map_err(|e| CoreError::Tool(format!("canonicalize parent: {e}")))?;
    if !parent_canon.starts_with(&matched_root) {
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

/// Atomically write `content` inside `workspace_root` using `O_NOFOLLOW` on Unix
/// and temp-file + rename in the destination directory.
pub fn atomic_write_in_workspace(
    workspace_root: &Path,
    raw: &str,
    content: &[u8],
) -> CoreResult<PathBuf> {
    atomic_write_in_roots(&[workspace_root.to_path_buf()], raw, content)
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
