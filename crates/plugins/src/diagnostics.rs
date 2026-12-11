//! Plugin environment diagnostics, deterministic package directory hashing, and
//! safe recursive filesystem copy helpers.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::log_store::PendingRestartItem;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexHealthCheck {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDiagnosticsReport {
    pub host_api_version: String,
    pub platform: String,
    pub profile: String,
    pub profile_dir: String,
    pub profile_dir_writable: bool,
    pub wasm_ptc_ready: bool,
    pub active_fibers_count: usize,
    pub active_capabilities_count: usize,
    pub installed_packages_count: usize,
    pub enabled_indexes_count: usize,
    pub pending_restarts: Vec<PendingRestartItem>,
    pub index_checks: Vec<IndexHealthCheck>,
}

/// Recursively copy `src` directory into `dst` (creating `dst` if needed),
/// skipping symlinks that escape `src` and hidden VCS metadata (`.git`).
pub fn copy_dir_safe(src: &Path, dst: &Path) -> Result<(), String> {
    let src_canon = src
        .canonicalize()
        .map_err(|e| format!("canonicalize source '{}': {e}", src.display()))?;
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("create destination '{}': {e}", dst.display()))?;
    copy_dir_inner(&src_canon, &src_canon, dst)
}

fn copy_dir_inner(root_canon: &Path, current: &Path, dst: &Path) -> Result<(), String> {
    let entries =
        std::fs::read_dir(current).map_err(|e| format!("read dir '{}': {e}", current.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == "node_modules" || name_str == "target" {
            continue;
        }
        let path = entry.path();
        let canon = path
            .canonicalize()
            .map_err(|e| format!("canonicalize '{}': {e}", path.display()))?;
        if !canon.starts_with(root_canon) {
            return Err(format!(
                "refusing to copy path '{}' escaping package root",
                path.display()
            ));
        }
        let target = dst.join(&name);
        if canon.is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("create dir '{}': {e}", target.display()))?;
            copy_dir_inner(root_canon, &canon, &target)?;
        } else if canon.is_file() {
            std::fs::copy(&canon, &target).map_err(|e| {
                format!("copy '{}' -> '{}': {e}", canon.display(), target.display())
            })?;
        }
    }
    Ok(())
}

/// Compute a deterministic SHA-256 hex digest over all regular files in `dir`.
pub fn compute_dir_sha256(dir: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_files_sorted(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, full) in files {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let bytes = std::fs::read(&full)
            .map_err(|e| format!("read '{}' for digest: {e}", full.display()))?;
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn collect_files_sorted(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("read dir '{}': {e}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_sorted(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Probe whether `dir` is writable by creating and deleting a temporary probe file.
pub fn check_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-probe-{}", uuid::Uuid::new_v4().simple()));
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}
