//! Unified `agistack-execd` transport launcher (Local, Docker, SSH) feeding
//! directly into `McpManager` for 100% byte-identical tool semantics, plus
//! Git Worktree workspace management.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use agistack_core::ports::{CoreError, CoreResult};
use agistack_mcp::{McpServerConfig, McpTransportConfig};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecdTransportMode {
    Local,
    Docker,
    Ssh,
}

impl ExecdTransportMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "docker" => Some(Self::Docker),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecdMountSpec {
    pub name: String,
    pub mode: ExecdTransportMode,
    /// Container name/id for `docker`, `user@host` for `ssh`, unused for `local`.
    pub target: Option<String>,
    pub workspace_root: String,
    pub binary_path: Option<String>,
    pub call_timeout_ms: u64,
}

fn validate_safe_token(label: &str, value: &str) -> CoreResult<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Plan(format!("{label} cannot be empty")));
    }
    if trimmed.starts_with('-')
        || trimmed
            .chars()
            .any(|c| matches!(c, ';' | '&' | '|' | '$' | '`' | '\n' | '\r' | '\0'))
    {
        return Err(CoreError::Plan(format!(
            "unsafe characters in {label}: '{value}'"
        )));
    }
    Ok(())
}

/// Auto-locate `agistack-execd` beside the running `agistack-host` binary,
/// falling back to `PATH`.
pub fn resolve_local_execd_binary() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(if cfg!(windows) {
                "agistack-execd.exe"
            } else {
                "agistack-execd"
            });
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    "agistack-execd".to_string()
}

/// Build an `McpServerConfig` that launches `agistack-execd` over `local`,
/// `docker exec -i`, or `ssh -T`, reusing `McpManager`'s stdio MCP client.
pub fn build_execd_mcp_config(spec: &ExecdMountSpec) -> CoreResult<McpServerConfig> {
    validate_safe_token("mount name", &spec.name)?;
    validate_safe_token("workspace_root", &spec.workspace_root)?;

    let execd_bin = spec
        .binary_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match spec.mode {
            ExecdTransportMode::Local => resolve_local_execd_binary(),
            ExecdTransportMode::Docker | ExecdTransportMode::Ssh => "agistack-execd".to_string(),
        });
    validate_safe_token("execd binary", &execd_bin)?;

    let transport = match spec.mode {
        ExecdTransportMode::Local => McpTransportConfig::Stdio {
            command: execd_bin,
            args: vec!["--workspace".into(), spec.workspace_root.clone()],
            env: BTreeMap::new(),
            cwd: None,
        },
        ExecdTransportMode::Docker => {
            let container = spec
                .target
                .as_deref()
                .ok_or_else(|| CoreError::Plan("docker mode requires target container".into()))?;
            validate_safe_token("docker target", container)?;
            McpTransportConfig::Stdio {
                command: "docker".into(),
                args: vec![
                    "exec".into(),
                    "-i".into(),
                    container.to_string(),
                    execd_bin,
                    "--workspace".into(),
                    spec.workspace_root.clone(),
                ],
                env: BTreeMap::new(),
                cwd: None,
            }
        }
        ExecdTransportMode::Ssh => {
            let host = spec
                .target
                .as_deref()
                .ok_or_else(|| CoreError::Plan("ssh mode requires target user@host".into()))?;
            validate_safe_token("ssh target", host)?;
            let remote_cmd = format!(
                "{} --workspace '{}'",
                execd_bin,
                spec.workspace_root.replace('\'', "'\\''")
            );
            McpTransportConfig::Stdio {
                command: "ssh".into(),
                args: vec![
                    "-T".into(),
                    "-o".into(),
                    "BatchMode=yes".into(),
                    host.to_string(),
                    remote_cmd,
                ],
                env: BTreeMap::new(),
                cwd: None,
            }
        }
    };

    Ok(McpServerConfig {
        name: spec.name.trim().to_string(),
        transport,
        call_timeout_ms: spec.call_timeout_ms.clamp(1_000, 300_000),
        enabled: true,
    })
}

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
    fn builds_safe_local_docker_and_ssh_execd_configs() {
        let local = build_execd_mcp_config(&ExecdMountSpec {
            name: "local-ws".into(),
            mode: ExecdTransportMode::Local,
            target: None,
            workspace_root: "/workspace".into(),
            binary_path: Some("/usr/local/bin/agistack-execd".into()),
            call_timeout_ms: 15_000,
        })
        .unwrap();
        assert!(matches!(local.transport, McpTransportConfig::Stdio { .. }));

        let docker = build_execd_mcp_config(&ExecdMountSpec {
            name: "dev-container".into(),
            mode: ExecdTransportMode::Docker,
            target: Some("agistack-dev".into()),
            workspace_root: "/app".into(),
            binary_path: None,
            call_timeout_ms: 15_000,
        })
        .unwrap();
        match docker.transport {
            McpTransportConfig::Stdio { command, args, .. } => {
                assert_eq!(command, "docker");
                assert_eq!(args[0], "exec");
                assert_eq!(args[2], "agistack-dev");
            }
            _ => panic!("expected stdio transport"),
        }

        let ssh = build_execd_mcp_config(&ExecdMountSpec {
            name: "remote-box".into(),
            mode: ExecdTransportMode::Ssh,
            target: Some("dev@10.0.0.5".into()),
            workspace_root: "/srv/repo".into(),
            binary_path: None,
            call_timeout_ms: 20_000,
        })
        .unwrap();
        match ssh.transport {
            McpTransportConfig::Stdio { command, args, .. } => {
                assert_eq!(command, "ssh");
                assert_eq!(args[3], "dev@10.0.0.5");
            }
            _ => panic!("expected stdio transport"),
        }

        // Shell injection rejected.
        assert!(build_execd_mcp_config(&ExecdMountSpec {
            name: "bad".into(),
            mode: ExecdTransportMode::Ssh,
            target: Some("dev@host;rm -rf /".into()),
            workspace_root: "/tmp".into(),
            binary_path: None,
            call_timeout_ms: 10_000,
        })
        .is_err());
    }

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
