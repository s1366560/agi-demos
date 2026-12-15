//! Git worktree management for session workspaces.
use agistack_core::ports::{CoreError, CoreResult};
use agistack_workspace_policy::validate_safe_token;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
    pub bare: bool,
}

#[derive(Clone)]
pub struct WorktreeService {
    workspace_root: std::sync::Arc<std::sync::RwLock<PathBuf>>,
}

impl WorktreeService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: std::sync::Arc::new(std::sync::RwLock::new(workspace_root.into())),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        if let Ok(mut guard) = self.workspace_root.write() {
            *guard = workspace_root.as_ref().to_path_buf();
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_root
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| PathBuf::from("."))
    }

    pub fn list(&self) -> CoreResult<Vec<WorktreeInfo>> {
        let ws = self.workspace_root();
        let out = Command::new("git")
            .args(agistack_core::HARDENED_GIT_ARGS)
            .args(["worktree", "list", "--porcelain"])
            .current_dir(&ws)
            .output()
            .map_err(|e| CoreError::Tool(format!("git worktree list failed: {e}")))?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut results = Vec::new();
        let mut current: Option<WorktreeInfo> = None;

        for line in stdout.lines() {
            if let Some(path) = line.strip_prefix("worktree ") {
                if let Some(prev) = current.take() {
                    results.push(prev);
                }
                current = Some(WorktreeInfo {
                    path: path.trim().to_string(),
                    head: String::new(),
                    branch: None,
                    bare: false,
                });
            } else if let Some(head) = line.strip_prefix("HEAD ") {
                if let Some(wt) = current.as_mut() {
                    wt.head = head.trim().to_string();
                }
            } else if let Some(branch) = line.strip_prefix("branch ") {
                if let Some(wt) = current.as_mut() {
                    wt.branch = Some(
                        branch
                            .trim()
                            .strip_prefix("refs/heads/")
                            .unwrap_or(branch.trim())
                            .to_string(),
                    );
                }
            } else if line.trim() == "bare" {
                if let Some(wt) = current.as_mut() {
                    wt.bare = true;
                }
            }
        }
        if let Some(last) = current {
            results.push(last);
        }
        Ok(results)
    }

    pub fn create(&self, branch: &str, dir_name: &str) -> CoreResult<WorktreeInfo> {
        validate_safe_token("branch", branch)?;
        validate_safe_token("dir_name", dir_name)?;
        if dir_name.contains('/') || dir_name.contains('\\') || dir_name.contains("..") {
            return Err(CoreError::Tool(
                "worktree dir_name must be a single directory segment".into(),
            ));
        }

        let ws = self.workspace_root();
        let worktrees_parent = ws
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(".agistack-worktrees");
        std::fs::create_dir_all(&worktrees_parent)
            .map_err(|e| CoreError::Tool(format!("create worktrees dir: {e}")))?;
        let target_path = worktrees_parent.join(dir_name);
        let target_str = target_path.to_string_lossy().to_string();

        let out = Command::new("git")
            .args(agistack_core::HARDENED_GIT_ARGS)
            .args(["worktree", "add", "-b", branch, &target_str])
            .current_dir(&ws)
            .output()
            .map_err(|e| CoreError::Tool(format!("git worktree add failed: {e}")))?;
        if !out.status.success() {
            return Err(CoreError::Tool(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }

        Ok(WorktreeInfo {
            path: target_str,
            head: String::new(),
            branch: Some(branch.to_string()),
            bare: false,
        })
    }

    pub fn remove(&self, path: &str) -> CoreResult<()> {
        let ws = self.workspace_root();
        let out = Command::new("git")
            .args(agistack_core::HARDENED_GIT_ARGS)
            .args(["worktree", "remove", "--force", "--", path])
            .current_dir(&ws)
            .output()
            .map_err(|e| CoreError::Tool(format!("git worktree remove failed: {e}")))?;
        if !out.status.success() {
            return Err(CoreError::Tool(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_service_create_and_remove_neutralize_git_hooks() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        assert!(Command::new("git")
            .args(["add", "README.md"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());

        let canary = base.path().join("hook_canary.txt");
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho PWN > '{}'\n", canary.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let svc = WorktreeService::new(&repo);
        let wt = svc.create("feat-safe", "wt-safe").unwrap();
        assert!(
            !canary.exists(),
            "WorktreeService::create must NOT execute post-checkout hooks"
        );
        let listed = svc.list().unwrap();
        assert!(listed
            .iter()
            .any(|w| w.branch.as_deref() == Some("feat-safe")));

        svc.remove(&wt.path).unwrap();
        assert!(
            !canary.exists(),
            "WorktreeService::remove must NOT execute post-checkout hooks"
        );
    }
}
