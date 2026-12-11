//! OS-sandboxed `bash`, git-filter-hardened `worktree`, and SSRF-guarded `web_fetch`.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agistack_core::ports::{CoreError, CoreResult};
use agistack_sandbox_local::{LocalSandboxRunner, SandboxPolicy};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::path_guard::{
    canonicalize_workspace_roots, resolve_existing_in_roots, resolve_write_in_workspace,
};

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
    tool_bash_with_roots(
        &[workspace.to_path_buf()],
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
    tool_bash_with_roots(
        &[workspace.to_path_buf()],
        input_json,
        allow_network,
        backend,
        docker_image,
    )
    .await
}

/// Execute a shell command with all mounted workspace folders attached as writable paths
/// in OS confinement (bwrap, Landlock, Seatbelt) or Docker container mounts.
pub async fn tool_bash_with_roots(
    roots: &[PathBuf],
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
    let labeled = canonicalize_workspace_roots(roots)?;
    let primary = &labeled[0].1;
    let extra_roots: Vec<PathBuf> = labeled.iter().skip(1).map(|(_, p)| p.clone()).collect();

    if backend == SandboxBackendMode::Docker {
        return run_docker_sandbox(
            &labeled,
            &args.command,
            args.cwd.as_deref(),
            allow_network,
            timeout_ms.unwrap_or(30_000),
            docker_image,
        )
        .await;
    }

    let mut policy = SandboxPolicy::for_workspace(primary);
    policy.writable_paths = extra_roots;
    policy.allow_network = allow_network;
    if let Some(ms) = timeout_ms {
        policy.timeout_ms = ms;
    }
    let runner = LocalSandboxRunner::new(policy)
        .map_err(|e| CoreError::Tool(format!("sandbox init failed: {e}")))?;

    let resolved_cwd = match args.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_cwd) => Some(resolve_existing_in_roots(roots, raw_cwd)?),
        None => None,
    };
    let out = runner
        .run(
            "/bin/sh",
            &["-c".to_string(), args.command],
            resolved_cwd.as_deref(),
        )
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
    labeled_roots: &[(String, PathBuf)],
    command: &str,
    cwd: Option<&str>,
    allow_network: bool,
    timeout_ms: u64,
    docker_image: &str,
) -> CoreResult<String> {
    let ws_canon = &labeled_roots[0].1;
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
    ]);
    for (idx, (label, extra_root)) in labeled_roots.iter().enumerate().skip(1) {
        let safe_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mount_name = if safe_label.is_empty() {
            format!("folder-{idx}")
        } else {
            safe_label
        };
        cmd.args([
            "-v",
            &format!("{}:/workspace-folders/{mount_name}", extra_root.display()),
        ]);
    }
    cmd.args(["-w", &container_workdir, image, "sh", "-c", command]);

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

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || (a == 169 && b == 254)
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0)
                || (a == 198 && (b == 18 || b == 19))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Fetch a public HTTP/HTTPS URL while denying SSRF targets (loopback, RFC1918,
/// IPv4-mapped IPv6, CGNAT, metadata IPs, DNS rebinding) and streaming with a hard byte cap.
pub async fn tool_web_fetch(input_json: &str) -> CoreResult<String> {
    let args: WebFetchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid web_fetch args: {e}")))?;
    let parsed =
        reqwest::Url::parse(&args.url).map_err(|e| CoreError::Tool(format!("invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::Tool(
            "SSRF_DENIED: only http and https schemes are allowed".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| CoreError::Tool("URL missing host".into()))?;
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    let lower_host = host_unbracketed.to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".internal")
        || lower_host == "metadata.google.internal"
    {
        return Err(CoreError::Tool(format!(
            "SSRF_DENIED: private or loopback host '{host}' blocked"
        )));
    }
    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(CoreError::Tool(format!(
                "SSRF_DENIED: private or loopback IP '{ip}' blocked"
            )));
        }
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host_unbracketed, port))
        .await
        .map_err(|e| CoreError::Tool(format!("SSRF_DENIED: DNS lookup failed for '{host}': {e}")))?
        .collect();
    if resolved.is_empty() {
        return Err(CoreError::Tool(format!(
            "SSRF_DENIED: host '{host}' resolved to no addresses"
        )));
    }
    for addr in &resolved {
        if is_blocked_ip(addr.ip()) {
            return Err(CoreError::Tool(format!(
                "SSRF_DENIED: host '{host}' resolved to blocked IP {}",
                addr.ip()
            )));
        }
    }

    // Pin verified resolved addresses to defeat DNS rebinding TOCTOU.
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none());
    if host_unbracketed.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(host_unbracketed, &resolved);
    }
    let client = builder
        .build()
        .map_err(|e| CoreError::Tool(e.to_string()))?;

    let mut resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| CoreError::Tool(format!("web_fetch failed: {e}")))?;
    let status = resp.status().as_u16();
    let cap = args.max_bytes.clamp(1024, 256 * 1024);
    let mut buf = Vec::with_capacity(cap.min(64 * 1024));
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| CoreError::Tool(e.to_string()))?
    {
        let remaining = cap.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(json!({
        "url": args.url,
        "status": status,
        "truncated": truncated,
        "body": String::from_utf8_lossy(&buf),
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
            "http://[::1]:8000/secret",
            "http://[::ffff:127.0.0.1]:8000/secret",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://100.64.0.1/internal",
            "http://169.254.169.254/latest/meta-data/",
            "http://metadata.google.internal/computeMetadata/v1/",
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
