//! OS-sandboxed `bash`, git-filter-hardened `worktree`, and SSRF-guarded `web_fetch`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use agistack_core::{
    hardened_git_args, LoopCancellation, SandboxMode, SubprocessPort, SubprocessRequest,
};
use agistack_net_guard::{read_response_bytes_truncated, NetGuardPolicy, ValidatedHttpClient};
use agistack_sandbox_docker::{DockerContainerRuntime, DockerSubprocessAdapter};
use agistack_sandbox_local::LocalSubprocessAdapter;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::path_guard::resolve_write_in_workspace;

pub const DEFAULT_DOCKER_SANDBOX_IMAGE: &str = "alpine:3.20";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackendMode {
    #[default]
    Local,
    Docker,
}

impl SandboxBackendMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" | "os_local" | "os" | "bwrap" | "seatbelt" => Some(Self::Local),
            "docker" | "container" => Some(Self::Docker),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Docker => "docker",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    command: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

/// Execution options for [`tool_bash_with_options`].
pub struct BashExecOptions<'a> {
    pub allow_network: bool,
    pub backend: SandboxBackendMode,
    pub sandbox_mode: SandboxMode,
    pub docker_image: &'a str,
    pub subprocess: Option<&'a dyn SubprocessPort>,
    pub cancel: Option<LoopCancellation>,
}

impl Default for BashExecOptions<'_> {
    fn default() -> Self {
        Self {
            allow_network: false,
            backend: SandboxBackendMode::Local,
            sandbox_mode: SandboxMode::WorkspaceWrite,
            docker_image: DEFAULT_DOCKER_SANDBOX_IMAGE,
            subprocess: None,
            cancel: None,
        }
    }
}

/// Execute a shell command inside `LocalSubprocessAdapter` (fail-closed OS confinement).
pub async fn tool_bash(
    workspace: &Path,
    input_json: &str,
    allow_network: bool,
) -> CoreResult<String> {
    tool_bash_with_backend(
        workspace,
        input_json,
        allow_network,
        SandboxBackendMode::Local,
        DEFAULT_DOCKER_SANDBOX_IMAGE,
    )
    .await
}

/// Execute a shell command using either the local OS sandbox (`bwrap`/Landlock/Seatbelt)
/// or an ephemeral hardened `bollard` Docker container (`cap_drop: ["ALL"]`, `no-new-privileges`, `pids_limit`).
pub async fn tool_bash_with_backend(
    workspace: &Path,
    input_json: &str,
    allow_network: bool,
    backend: SandboxBackendMode,
    docker_image: &str,
) -> CoreResult<String> {
    tool_bash_with_options(
        workspace,
        input_json,
        BashExecOptions {
            allow_network,
            backend,
            sandbox_mode: SandboxMode::WorkspaceWrite,
            docker_image,
            subprocess: None,
            cancel: None,
        },
    )
    .await
}

/// Execute a shell command routed through [`SubprocessPort`] (injected override,
/// `DockerSubprocessAdapter`, or fail-closed `LocalSubprocessAdapter`).
pub async fn tool_bash_with_options(
    workspace: &Path,
    input_json: &str,
    opts: BashExecOptions<'_>,
) -> CoreResult<String> {
    tool_bash_with_root_options(&[workspace.to_path_buf()], input_json, opts).await
}

pub async fn tool_bash_with_roots(
    roots: &[PathBuf],
    input_json: &str,
    allow_network: bool,
    backend: SandboxBackendMode,
    docker_image: &str,
) -> CoreResult<String> {
    tool_bash_with_root_options(
        roots,
        input_json,
        BashExecOptions {
            allow_network,
            backend,
            docker_image,
            ..Default::default()
        },
    )
    .await
}

pub async fn tool_bash_with_root_options(
    roots: &[PathBuf],
    input_json: &str,
    opts: BashExecOptions<'_>,
) -> CoreResult<String> {
    let args: BashArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid bash args: {e}")))?;
    if args.command.trim().is_empty() {
        return Err(CoreError::ToolRejected(
            "bash command must not be empty".into(),
        ));
    }
    let timeout_ms = args
        .timeout_ms
        .map(|ms| ms.clamp(500, 120_000))
        .unwrap_or(30_000);

    if opts.backend == SandboxBackendMode::Docker && opts.docker_image.trim_start().starts_with('-')
    {
        return Err(CoreError::Tool("Invalid Docker image".into()));
    }
    let labeled = crate::workspace_roots::canonical_snapshot(roots).await?;
    let workspace = &labeled[0].1;
    let mut req = SubprocessRequest::new(
        "/bin/sh",
        vec!["-c".to_string(), args.command],
        workspace.to_string_lossy().into_owned(),
    )
    .with_writable_paths(
        labeled
            .iter()
            .skip(1)
            .map(|(_, p)| p.to_string_lossy().into_owned())
            .collect(),
    )
    .with_mode(opts.sandbox_mode)
    .with_allow_network(opts.allow_network)
    .with_timeout_ms(timeout_ms)
    .with_cancel(opts.cancel);
    if let Some(cwd) = args.cwd {
        let (idx, rel) = crate::workspace_roots::route(&labeled, &cwd)?;
        let resolved = if labeled.len() > 1 {
            let root = &labeled[idx].1;
            let path = crate::path_guard::lexical_normalize(&root.join(rel));
            if !path.starts_with(root) {
                return Err(CoreError::Tool(
                    "PATH_ESCAPE_DENIED: cwd escapes workspace".into(),
                ));
            }
            path.to_string_lossy().into_owned()
        } else {
            cwd
        };
        req = req.with_cwd(resolved);
    }

    let out = if let Some(port) = opts.subprocess {
        port.run(req).await?
    } else if opts.backend == SandboxBackendMode::Docker {
        let image = if opts.docker_image.trim().is_empty() {
            DEFAULT_DOCKER_SANDBOX_IMAGE
        } else {
            opts.docker_image.trim()
        };
        let runtime = DockerContainerRuntime::connect().await.map_err(|e| {
            CoreError::Tool(format!(
                "docker sandbox launch failed (is Docker daemon running?): {e}"
            ))
        })?;
        DockerSubprocessAdapter::new(Arc::new(runtime), image)
            .run(req)
            .await?
    } else {
        LocalSubprocessAdapter::new().run(req).await?
    };

    let mut payload = json!({
        "exit_code": out.exit_code,
        "stdout": out.stdout,
        "stderr": out.stderr,
        "stdout_truncated": out.stdout_truncated,
        "stderr_truncated": out.stderr_truncated,
        "timed_out": out.timed_out,
        "cancelled": out.cancelled,
        "duration_ms": out.duration_ms,
        "sandbox_backend": out.backend,
    });
    if let Some(denial) = out.denial {
        payload["denial"] = serde_json::to_value(denial).unwrap_or(serde_json::Value::Null);
    }
    Ok(payload.to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorktreeArgs {
    action: String,
    #[serde(default)]
    folder_root: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

/// Hardened git worktree management neutralizing `.gitattributes` filter/hook RCE.
pub async fn tool_worktree(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_worktree_with_options(workspace, input_json, SandboxMode::WorkspaceWrite, None).await
}

async fn resolve_write_in_workspace_async(
    workspace: &Path,
    rel: &str,
) -> CoreResult<std::path::PathBuf> {
    let ws = workspace.to_path_buf();
    let rel_owned = rel.to_string();
    tokio::task::spawn_blocking(move || resolve_write_in_workspace(&ws, &rel_owned))
        .await
        .map_err(|e| CoreError::Tool(format!("worktree path resolve task failed: {e}")))?
}

/// Hardened git worktree management routed through [`SubprocessPort`] using shared
/// [`agistack_core::HARDENED_GIT_ARGS`].
pub async fn tool_worktree_with_options(
    workspace: &Path,
    input_json: &str,
    sandbox_mode: SandboxMode,
    subprocess: Option<&dyn SubprocessPort>,
) -> CoreResult<String> {
    let root = tokio::fs::canonicalize(workspace)
        .await
        .map_err(|err| CoreError::Tool(format!("invalid worktree folder: {err}")))?;
    tool_worktree_with_roots(&[root], input_json, sandbox_mode, subprocess).await
}

/// Never let Git discover a repository above a selected plain folder. The
/// subprocess receives only its own mount, with no additional writable paths.
pub(crate) async fn tool_worktree_with_roots(
    roots: &[PathBuf],
    input_json: &str,
    sandbox_mode: SandboxMode,
    subprocess: Option<&dyn SubprocessPort>,
) -> CoreResult<String> {
    let args: WorktreeArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid worktree args: {e}")))?;
    let labeled = crate::workspace_roots::workspace_root_labels(roots);
    let selected = match args.folder_root.as_deref() {
        Some(raw) => labeled
            .iter()
            .find(|(label, root)| raw == label || root.to_str() == Some(raw)),
        None => labeled.first(),
    }
    .ok_or_else(|| CoreError::Tool("worktree folder_root is not a workspace mount".into()))?;
    let workspace = &selected.1;
    if tokio::fs::canonicalize(workspace).await.as_ref().ok() != Some(workspace) {
        return Err(CoreError::Tool(
            "worktree folder unavailable or changed".into(),
        ));
    }
    let metadata = tokio::fs::symlink_metadata(workspace.join(".git")).await;
    if !metadata.is_ok_and(|m| m.is_file() || m.is_dir()) {
        return Err(CoreError::Tool(
            "selected folder is not a Git checkout".into(),
        ));
    }
    let mut git_args = hardened_git_args(["--git-dir=.git", "--work-tree=.", "worktree"]);
    let effective_mode = match args.action.as_str() {
        "list" => {
            git_args.push("list".into());
            git_args.push("--porcelain".into());
            if sandbox_mode == SandboxMode::DangerFullAccess {
                SandboxMode::DangerFullAccess
            } else {
                SandboxMode::ReadOnly
            }
        }
        "add" => {
            let rel = args
                .path
                .as_deref()
                .ok_or_else(|| CoreError::Tool("worktree add requires path".into()))?;
            let target = resolve_write_in_workspace_async(workspace, rel).await?;
            git_args.push("add".into());
            if let Some(branch) = &args.branch {
                git_args.push("-b".into());
                git_args.push(branch.clone());
            }
            git_args.push(target.display().to_string());
            sandbox_mode
        }
        "remove" => {
            let rel = args
                .path
                .as_deref()
                .ok_or_else(|| CoreError::Tool("worktree remove requires path".into()))?;
            let target = resolve_write_in_workspace_async(workspace, rel).await?;
            git_args.push("remove".into());
            git_args.push(target.display().to_string());
            sandbox_mode
        }
        other => {
            return Err(CoreError::Tool(format!(
                "unsupported worktree action '{other}' (expected list|add|remove)"
            )));
        }
    };

    let req = SubprocessRequest::new("git", git_args, workspace.to_string_lossy().into_owned())
        .with_mode(effective_mode);
    let out = if let Some(port) = subprocess {
        port.run(req)
            .await
            .map_err(|e| CoreError::Tool(format!("git worktree failed: {e}")))?
    } else {
        LocalSubprocessAdapter::new()
            .run(req)
            .await
            .map_err(|e| CoreError::Tool(format!("git worktree failed: {e}")))?
    };

    if out.exit_code != 0 {
        return Err(CoreError::Tool(format!(
            "git worktree exited with {}: {}",
            out.exit_code, out.stderr
        )));
    }
    Ok(json!({ "action": args.action, "stdout": out.stdout }).to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebFetchArgs {
    url: String,
    #[serde(default = "default_fetch_bytes")]
    max_bytes: usize,
}

fn default_fetch_bytes() -> usize {
    64 * 1024
}

/// Fetch a public HTTP/HTTPS URL while denying SSRF targets (loopback, RFC1918,
/// IPv4-mapped IPv6, CGNAT, metadata IPs, DNS rebinding) and streaming with a hard byte cap.
pub async fn tool_web_fetch(input_json: &str) -> CoreResult<String> {
    let args: WebFetchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid web_fetch args: {e}")))?;
    let cap = args.max_bytes.clamp(1024, 256 * 1024);
    let policy = NetGuardPolicy::global_for(agistack_net_guard::NetworkPurpose::WebFetch)
        .with_timeout(Duration::from_secs(20))
        .with_connect_timeout(Duration::from_secs(10))
        .with_max_response_bytes(cap);

    let (client, parsed) = ValidatedHttpClient::new(policy)
        .prepare_url(&args.url)
        .await
        .map_err(|e| CoreError::Tool(e.to_string()))?;

    let resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| CoreError::Tool(format!("web_fetch failed: {e}")))?;
    let status = resp.status().as_u16();
    let bounded = read_response_bytes_truncated(resp, cap)
        .await
        .map_err(|e| CoreError::Tool(e.to_string()))?;

    Ok(json!({
        "url": args.url,
        "status": status,
        "truncated": bounded.truncated,
        "body": String::from_utf8_lossy(&bounded.bytes),
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use agistack_core::{SandboxDenialClass, SubprocessOutput, HARDENED_GIT_ARGS};
    use async_trait::async_trait;

    use super::*;

    struct RecordingSubprocess {
        seen: Mutex<Vec<SubprocessRequest>>,
        response: SubprocessOutput,
    }

    #[async_trait]
    impl SubprocessPort for RecordingSubprocess {
        async fn run(&self, req: SubprocessRequest) -> CoreResult<SubprocessOutput> {
            self.seen.lock().unwrap().push(req);
            Ok(self.response.clone())
        }
    }

    #[tokio::test]
    async fn tool_bash_and_worktree_forward_options_and_hardened_git_args() {
        let ws = tempfile::tempdir().unwrap();
        let mock_bash = RecordingSubprocess {
            seen: Mutex::new(Vec::new()),
            response: SubprocessOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: "Read-only file system".into(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: false,
                duration_ms: 7,
                backend: "linux_bubblewrap".into(),
                denial: Some(SandboxDenialClass::PolicyDenied {
                    backend: "linux_bubblewrap".into(),
                    matched_signature: "read-only file system".into(),
                }),
            },
        };

        let bash_out = tool_bash_with_options(
            ws.path(),
            &json!({ "command": "touch x", "cwd": "sub", "timeout_ms": 5000 }).to_string(),
            BashExecOptions {
                allow_network: true,
                backend: SandboxBackendMode::Local,
                sandbox_mode: SandboxMode::ReadOnly,
                docker_image: DEFAULT_DOCKER_SANDBOX_IMAGE,
                subprocess: Some(&mock_bash),
                cancel: None,
            },
        )
        .await
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&bash_out).unwrap();
        assert_eq!(parsed["exit_code"], 1);
        assert_eq!(parsed["cancelled"], false);
        assert_eq!(parsed["denial"]["kind"], "policy_denied");
        {
            let recorded = mock_bash.seen.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].mode, SandboxMode::ReadOnly);
            assert!(recorded[0].allow_network);
            assert_eq!(recorded[0].cwd.as_deref(), Some("sub"));
            assert_eq!(recorded[0].timeout_ms, 5000);
        }

        std::fs::create_dir(ws.path().join(".git")).unwrap();
        let mock_git = RecordingSubprocess {
            seen: Mutex::new(Vec::new()),
            response: SubprocessOutput {
                exit_code: 0,
                stdout: "worktree /tmp/ws\n".into(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: false,
                duration_ms: 3,
                backend: "linux_bubblewrap".into(),
                denial: None,
            },
        };
        let wt_out = tool_worktree_with_options(
            ws.path(),
            &json!({ "action": "list" }).to_string(),
            SandboxMode::WorkspaceWrite,
            Some(&mock_git),
        )
        .await
        .unwrap();
        assert!(wt_out.contains("worktree /tmp/ws"));
        let git_reqs = mock_git.seen.lock().unwrap();
        assert_eq!(git_reqs.len(), 1);
        assert_eq!(git_reqs[0].program, "git");
        assert_eq!(git_reqs[0].mode, SandboxMode::ReadOnly);
        for (i, expected) in HARDENED_GIT_ARGS.iter().enumerate() {
            assert_eq!(git_reqs[0].args[i], *expected);
        }
    }

    #[tokio::test]
    async fn workspace_worktree_tool_limits_command_to_one_selected_mount() {
        use crate::{BuiltinToolCallOptions, BuiltinToolsHost};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let roots = [root.join("a"), root.join("b")];
        for path in &roots {
            std::fs::create_dir_all(path.join(".git")).unwrap();
        }
        let host = BuiltinToolsHost::new(&root, "default");
        let git = RecordingSubprocess {
            seen: Mutex::new(Vec::new()),
            response: SubprocessOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: false,
                duration_ms: 1,
                backend: "test".into(),
                denial: None,
            },
        };
        let invoke = async |input: serde_json::Value| {
            host.call_with_roots(
                "worktree",
                &input.to_string(),
                &roots,
                BuiltinToolCallOptions {
                    subprocess: Some(&git),
                    ..Default::default()
                },
            )
            .await
        };
        invoke(json!({"action":"list"})).await.unwrap();
        invoke(json!({"action":"list","folder_root":"b"}))
            .await
            .unwrap();
        invoke(json!({"action":"add","folder_root":roots[1],"path":"topic"}))
            .await
            .unwrap();
        for invalid in [
            root.clone(),
            roots[0].join(".git"),
            PathBuf::from("a/../b"),
            PathBuf::from(""),
        ] {
            assert!(invoke(json!({"action":"list","folder_root":invalid}))
                .await
                .is_err());
        }
        assert!(
            invoke(json!({"action":"remove","folder_root":"b","path":roots[0]}))
                .await
                .is_err()
        );
        std::fs::remove_dir(roots[1].join(".git")).unwrap();
        assert!(invoke(json!({"action":"list","folder_root":"b"}))
            .await
            .is_err());
        #[cfg(unix)]
        {
            std::fs::remove_dir(&roots[1]).unwrap();
            std::os::unix::fs::symlink(&roots[0], &roots[1]).unwrap();
            assert!(invoke(json!({"action":"list","folder_root":"b"}))
                .await
                .is_err());
        }
        let requests = git.seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(Path::new(&requests[0].workspace_root), roots[0]);
        assert_eq!(requests[1].mode, SandboxMode::ReadOnly);
        for request in &requests[1..] {
            assert_eq!(Path::new(&request.workspace_root), roots[1]);
            assert!(request.args.iter().any(|arg| arg == "--git-dir=.git"));
            assert!(request.writable_paths.is_empty());
        }
        assert_eq!(
            Path::new(requests[2].args.last().unwrap()),
            roots[1].join("topic")
        );
    }

    #[tokio::test]
    async fn default_tool_bash_fails_closed_when_os_confinement_unavailable() {
        if !agistack_sandbox_local::os_confinement_available() {
            let ws = tempfile::tempdir().unwrap();
            let err = tool_bash(
                ws.path(),
                &json!({ "command": "echo hi" }).to_string(),
                false,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("OS confinement is unavailable"),
                "expected fail-closed confinement error, got: {err}"
            );
        }
    }

    #[tokio::test]
    async fn docker_image_cannot_supply_run_flags() {
        let blocked = tool_bash_with_backend(
            &std::env::current_dir().unwrap(),
            r#"{"command":"true"}"#,
            false,
            SandboxBackendMode::Docker,
            "--option",
        )
        .await;
        assert!(blocked
            .unwrap_err()
            .to_string()
            .contains("Invalid Docker image"));
    }

    #[tokio::test]
    async fn red_team_web_fetch_blocks_loopback_and_cloud_metadata_ssrf() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
                for bad in [
                    "http://127.0.0.1:8000/health",
                    "http://localhost:8000/secret",
                    "http://localhost./secret",
                    "http://[::1]:8000/secret",
                    "http://[::ffff:127.0.0.1]:8000/secret",
                    "http://[::ffff:169.254.169.254]/latest/meta-data/",
                    "http://0.0.0.0/secret",
                    "http://0.1.2.3/secret",
                    "http://10.0.0.1/internal",
                    "http://172.16.0.1/internal",
                    "http://192.168.1.1/internal",
                    "http://100.64.0.1/internal",
                    "http://169.254.169.254/latest/meta-data/",
                    "http://224.0.0.1/multicast",
                    "http://[fc00::1]/ula",
                    "http://[fe80::1]/link-local",
                    "http://[fd00:ec2::254]/latest/meta-data/",
                    "http://[64:ff9b::169.254.169.254]/latest/meta-data/",
                    "http://[2002:a9fe:a9fe::1]/latest/meta-data/",
                    "http://metadata.google.internal/computeMetadata/v1/",
                    "http://metadata.google.internal./computeMetadata/v1/",
                    "file:///etc/passwd",
                ] {
                    let err = tool_web_fetch(&json!({ "url": bad }).to_string())
                        .await
                        .unwrap_err();
                    assert!(
                        err.to_string().contains("SSRF_DENIED"),
                        "expected SSRF_DENIED for {bad}, got {err}"
                    );
                    assert!(
                        matches!(err, CoreError::Tool(_)),
                        "SSRF policy denial for {bad} must retain CoreError::Tool, got {err:?}"
                    );
                }
            },
        )
        .await;
    }

    #[tokio::test]
    async fn local_input_errors_return_tool_rejected_while_security_checks_stay_tool_error() {
        let missing_url = tool_web_fetch("{}").await.unwrap_err();
        assert!(
            matches!(missing_url, CoreError::ToolRejected(_)),
            "expected ToolRejected for missing url, got {missing_url:?}"
        );

        let ws = tempfile::tempdir().unwrap();
        let bad_bash = tool_bash_with_root_options(
            &[ws.path().to_path_buf()],
            "{}",
            BashExecOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_bash, CoreError::ToolRejected(_)));

        let empty_bash = tool_bash_with_root_options(
            &[ws.path().to_path_buf()],
            r#"{"command":"   "}"#,
            BashExecOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(empty_bash, CoreError::ToolRejected(_)));

        let bad_docker_image = tool_bash_with_root_options(
            &[ws.path().to_path_buf()],
            r#"{"command":"echo ok"}"#,
            BashExecOptions {
                backend: SandboxBackendMode::Docker,
                docker_image: "-malicious",
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(bad_docker_image, CoreError::Tool(_)),
            "security check must stay CoreError::Tool, got {bad_docker_image:?}"
        );

        let bad_worktree = tool_worktree_with_roots(
            &[ws.path().to_path_buf()],
            "{}",
            SandboxMode::WorkspaceWrite,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_worktree, CoreError::ToolRejected(_)));
    }
}
