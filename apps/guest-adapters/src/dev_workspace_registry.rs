//! Native desktop folder grants and read-only Git metadata for the workspace plugin.
use std::path::{Path, PathBuf};

use agistack_dev_workspace::filesystem::read_git_branch;
use agistack_dev_workspace::WorkspaceFolderPort;
use agistack_workspace_policy::dev_workspace_fs::{
    validate_mounted_root, validate_workspace_root_allowed,
};
#[derive(Debug, Clone)]
pub struct DesktopFolders;
impl WorkspaceFolderPort for DesktopFolders {
    fn canonicalize_or_keep(path: &Path) -> PathBuf {
        canonicalize_or_keep(path)
    }
    fn mounted(path: &Path) -> Result<(), String> {
        validate_mounted_root(path)
    }
    fn resolve(raw: &str) -> Result<PathBuf, (u16, String)> {
        validate_and_canonicalize_folder(raw)
    }
    fn branch(path: &Path) -> Option<String> {
        validate_mounted_root(path).ok()?;
        read_git_branch(path)
    }
}

pub fn canonicalize_or_keep(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub fn validate_and_canonicalize_folder(raw: &str) -> Result<PathBuf, (u16, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((400, "folder path is required".into()));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_dir() {
        return Err((
            400,
            format!("workspace directory does not exist: {trimmed}"),
        ));
    }
    let canon = candidate
        .canonicalize()
        .map_err(|e| (400u16, format!("failed to resolve workspace path: {e}")))?;
    if let Err(err) = validate_workspace_root_allowed(&canon) {
        return Err((403, err));
    }
    Ok(canon)
}
