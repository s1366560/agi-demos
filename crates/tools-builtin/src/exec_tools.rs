//! OS-sandboxed `bash`, git-filter-hardened `worktree`, and SSRF-guarded `web_fetch`.

use std::path::Path;
use std::time::{Duration, Instant};

use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{read_response_bytes_truncated, NetGuardPolicy, ValidatedHttpClient};
use agistack_sandbox_local::{LocalSandboxRunner, SandboxPolicy};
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
            "local" | "os" | "bwrap" | "seatbelt" => Some(Self::Local),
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

/// Execute a shell command inside `LocalSandboxRunner` (OS confinement + env allowlist + process-group kill).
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
/// or an ephemeral hardened Docker container (`--cap-drop ALL`, `no-new-privileges`, `pids-limit`).
pub async fn tool_bash_with_backend(
    workspace: &Path,
    input_json: &str,
    allow_network: bool,
    backend: SandboxBackendMode,
    docker_image: &str,
) -> CoreResult<String> {
    let args: BashArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid bash args: {e}")))?;
    if args.command.trim().is_empty() {
        return Err(CoreError::Tool("bash command must not be empty".into()));
    }
    let timeout_ms = args.timeout_ms.map(|ms| ms.clamp(500, 120_000));

    if backend == SandboxBackendMode::Docker {
        return run_docker_sandbox(
            workspace,
            &args.command,
            args.cwd.as_deref(),
            allow_network,
            timeout_ms.unwrap_or(30_000),
            docker_image,
        )
        .await;
    }

    let mut policy = SandboxPolicy::for_workspace(workspace);
    policy.allow_network = allow_network;
    if let Some(ms) = timeout_ms {
        policy.timeout_ms = ms;
    }
    let runner = LocalSandboxRunner::new(policy)
        .map_err(|e| CoreError::Tool(format!("sandbox init failed: {e}")))?;

    let cwd_path = args.cwd.as_deref().map(Path::new);
    let out = runner
        .run("/bin/sh", &["-c".to_string(), args.command], cwd_path)
        .await
        .map_err(|e| CoreError::Tool(format!("sandbox exec failed: {e}")))?;

    Ok(json!({
        "exit_code": out.exit_code,
        "stdout": out.stdout,
        "stderr": out.stderr,
        "stdout_truncated": out.stdout_truncated,
        "stderr_truncated": out.stderr_truncated,
        "timed_out": out.timed_out,
        "duration_ms": out.duration_ms,
        "sandbox_backend": out.backend,
    })
    .to_string())
}

async fn run_docker_sandbox(
    workspace: &Path,
    command: &str,
    cwd: Option<&str>,
    allow_network: bool,
    timeout_ms: u64,
    docker_image: &str,
) -> CoreResult<String> {
    let ws_canon = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let container_workdir = match cwd {
        Some(rel) if !rel.trim().is_empty() => {
            let clean = rel.trim().trim_start_matches('/');
            if clean.contains("..") {
                return Err(CoreError::Tool(
                    "docker sandbox cwd must stay within workspace".into(),
                ));
            }
            format!("/workspace/{clean}")
        }
        _ => "/workspace".to_string(),
    };
    let image = if docker_image.trim().is_empty() {
        DEFAULT_DOCKER_SANDBOX_IMAGE
    } else {
        docker_image.trim()
    };

    let started = Instant::now();
    let mut cmd = tokio::process::Command::new("docker");
    cmd.args([
        "run",
        "--rm",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--pids-limit",
        "256",
        "--network",
        if allow_network { "bridge" } else { "none" },
        "-v",
        &format!("{}:/workspace", ws_canon.display()),
        "-w",
        &container_workdir,
        image,
        "sh",
        "-c",
        command,
    ]);

    let run = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output()).await;
    let duration_ms = started.elapsed().as_millis() as u64;
    match run {
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            Ok(json!({
                "exit_code": output.status.code().unwrap_or(-1),
                "stdout": stdout,
                "stderr": stderr,
                "stdout_truncated": false,
                "stderr_truncated": false,
                "timed_out": false,
                "duration_ms": duration_ms,
                "sandbox_backend": format!("docker:{image}"),
            })
            .to_string())
        }
        Ok(Err(err)) => Err(CoreError::Tool(format!(
            "docker sandbox launch failed (is Docker daemon running?): {err}"
        ))),
        Err(_) => Ok(json!({
            "exit_code": -1,
            "stdout": "",
            "stderr": format!("docker sandbox command timed out after {timeout_ms}ms"),
            "stdout_truncated": false,
            "stderr_truncated": false,
            "timed_out": true,
            "duration_ms": duration_ms,
            "sandbox_backend": format!("docker:{image}"),
        })
        .to_string()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorktreeArgs {
    action: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    branch: Option<String>,
}

/// Hardened git worktree management neutralizing `.gitattributes` filter/hook RCE.
pub async fn tool_worktree(workspace: &Path, input_json: &str) -> CoreResult<String> {
    let args: WorktreeArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid worktree args: {e}")))?;

    // Neutralize arbitrary clean/smudge/process filters and hooks during worktree checkout.
    let mut git_args: Vec<String> = vec![
        "-c".into(),
        "core.hooksPath=/dev/null".into(),
        "-c".into(),
        "filter.lfs.clean=".into(),
        "-c".into(),
        "filter.lfs.smudge=".into(),
        "-c".into(),
        "filter.lfs.process=".into(),
        "worktree".into(),
    ];

    match args.action.as_str() {
        "list" => {
            git_args.push("list".into());
            git_args.push("--porcelain".into());
        }
        "add" => {
            let rel = args
                .path
                .as_deref()
                .ok_or_else(|| CoreError::Tool("worktree add requires path".into()))?;
            let target = resolve_write_in_workspace(workspace, rel)?;
            git_args.push("add".into());
            if let Some(branch) = &args.branch {
                git_args.push("-b".into());
                git_args.push(branch.clone());
            }
            git_args.push(target.display().to_string());
        }
        "remove" => {
            let rel = args
                .path
                .as_deref()
                .ok_or_else(|| CoreError::Tool("worktree remove requires path".into()))?;
            let target = resolve_write_in_workspace(workspace, rel)?;
            git_args.push("remove".into());
            git_args.push(target.display().to_string());
        }
        other => {
            return Err(CoreError::Tool(format!(
                "unsupported worktree action '{other}' (expected list|add|remove)"
            )));
        }
    }

    let policy = SandboxPolicy::for_workspace(workspace);
    let runner = LocalSandboxRunner::new(policy)
        .map_err(|e| CoreError::Tool(format!("sandbox init failed: {e}")))?;
    let out = runner
        .run("git", &git_args, None)
        .await
        .map_err(|e| CoreError::Tool(format!("git worktree failed: {e}")))?;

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
        .map_err(|e| CoreError::Tool(format!("invalid web_fetch args: {e}")))?;
    let cap = args.max_bytes.clamp(1024, 256 * 1024);
    let policy = NetGuardPolicy::strict()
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
    use super::*;

    #[tokio::test]
    async fn red_team_web_fetch_blocks_loopback_and_cloud_metadata_ssrf() {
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
        }
    }
}
