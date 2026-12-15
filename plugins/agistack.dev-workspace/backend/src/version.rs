//! Hash the complete file, not the truncated diff. A staged change or a new
//! checkout target must invalidate the review even if the file bytes match.
use super::{hardened_git, CoreError, CoreResult, Path, PathBuf, WorkspaceSnapshot};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Component;

pub(super) fn safe_path(root: &Path, path: &str) -> Option<PathBuf> {
    if path.is_empty() {
        return None;
    }
    let mut candidate = root.to_path_buf();
    for part in Path::new(path).components() {
        let Component::Normal(name) = part else {
            return None;
        };
        if name.eq_ignore_ascii_case(".git") {
            return None;
        }
        candidate.push(name);
        match candidate.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return None,
            Err(e) if e.kind() != ErrorKind::NotFound => return None,
            _ => {}
        }
    }
    if candidate.exists() && !candidate.is_file() {
        return None;
    }
    Some(candidate)
}

pub(super) fn version(
    snapshot: &WorkspaceSnapshot,
    root: &Path,
    path: &str,
    code: &str,
) -> CoreResult<String> {
    let unavailable = || CoreError::Tool("unable to bind workspace file version".into());
    let file = safe_path(root, path).ok_or_else(unavailable)?;
    let head = hardened_git(root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .map_err(|_| unavailable())?;
    // An unborn branch has no HEAD but can still contain untracked files.
    if !head.status.success() && head.status.code() != Some(1) {
        return Err(unavailable());
    }
    let index = hardened_git(root)
        .args(["ls-files", "--stage", "-z", "--", path])
        .output()
        .map_err(|_| unavailable())?;
    if !index.status.success() {
        return Err(unavailable());
    }
    let mut hash = Sha256::new();
    let binding = serde_json::to_vec(&(snapshot, root, path, code)).map_err(|_| unavailable())?;
    for field in [binding, head.stdout, index.stdout] {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field);
    }
    match File::open(&file) {
        Ok(mut f) => {
            let metadata = f.metadata().map_err(|_| unavailable())?;
            if !metadata.is_file() {
                return Err(unavailable());
            }
            hash.update(b"file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                hash.update(metadata.dev().to_le_bytes());
                hash.update(metadata.ino().to_le_bytes());
                hash.update(metadata.ctime().to_le_bytes());
                hash.update(metadata.ctime_nsec().to_le_bytes());
                hash.update(metadata.permissions().mode().to_le_bytes());
            }
            std::io::copy(&mut f, &mut hash).map_err(|_| unavailable())?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(file).is_err() => {
            hash.update(b"absent")
        }
        Err(_) => return Err(unavailable()),
    };
    Ok(format!("{:x}", hash.finalize()))
}
