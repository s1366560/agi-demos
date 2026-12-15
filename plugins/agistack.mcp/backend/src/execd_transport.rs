//! Unified `agistack-execd` transport launcher (Local, Docker, SSH) feeding
//! directly into `McpManager` for 100% byte-identical tool semantics.

use agistack_workspace_policy::validate_safe_token;
use std::collections::BTreeMap;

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
}
