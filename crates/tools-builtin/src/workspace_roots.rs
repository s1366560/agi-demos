//! Dispatch each labeled or absolute path to one grant, then apply its full
//! single-root containment checks. Invalid grants must never promote another
//! folder to primary or redirect an in-flight write.
use crate::path_guard::{
    atomic_write_in_workspace, resolve_existing_in_workspace, resolve_write_in_workspace,
};
pub use agistack_core::fs_port::workspace::{route, workspace_root_labels};
use agistack_core::ports::{CoreError, CoreResult};
use std::fs;
use std::path::PathBuf;

pub fn canonicalize_workspace_roots(roots: &[PathBuf]) -> CoreResult<Vec<(String, PathBuf)>> {
    if roots.is_empty() {
        return Err(CoreError::Tool("no workspace roots configured".into()));
    }
    let mut canonical = Vec::new();
    for root in roots {
        let canon = fs::canonicalize(root)
            .map_err(|e| CoreError::Tool(format!("invalid workspace root: {e}")))?;
        if !canon.is_dir() {
            return Err(CoreError::Tool("workspace root must be a directory".into()));
        }
        if !canonical.contains(&canon) {
            canonical.push(canon);
        }
    }
    Ok(workspace_root_labels(&canonical))
}

pub fn resolve_existing_in_roots(roots: &[PathBuf], raw: &str) -> CoreResult<PathBuf> {
    let labeled = canonicalize_workspace_roots(roots)?;
    let (idx, path) = route(&labeled, raw)?;
    resolve_existing_in_workspace(&labeled[idx].1, path)
}

pub fn resolve_write_in_roots(roots: &[PathBuf], raw: &str) -> CoreResult<(PathBuf, PathBuf)> {
    let labeled = canonicalize_workspace_roots(roots)?;
    let (idx, path) = route(&labeled, raw)?;
    let root = &labeled[idx].1;
    Ok((root.clone(), resolve_write_in_workspace(root, path)?))
}

pub fn atomic_write_in_roots(roots: &[PathBuf], raw: &str, content: &[u8]) -> CoreResult<PathBuf> {
    let labeled = canonicalize_workspace_roots(roots)?;
    let (idx, path) = route(&labeled, raw)?;
    atomic_write_in_workspace(&labeled[idx].1, path, content)
}

pub(crate) async fn canonical_snapshot(roots: &[PathBuf]) -> CoreResult<Vec<(String, PathBuf)>> {
    let snapshot = roots.to_vec();
    tokio::task::spawn_blocking(move || canonicalize_workspace_roots(&snapshot))
        .await
        .map_err(|err| CoreError::Tool(format!("resolve workspace roots: {err}")))?
}
