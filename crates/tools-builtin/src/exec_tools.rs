//! OS-sandboxed `bash`, git-filter-hardened `worktree`, and SSRF-guarded `web_fetch`.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use agistack_sandbox_local::{LocalSandboxRunner, SandboxPolicy};
use serde::Deserialize;
use serde_json::json;

use crate::path_guard::resolve_write_in_workspace;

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
    let args: BashArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid bash args: {e}")))?;
    if args.command.trim().is_empty() {
        return Err(CoreError::Tool("bash command must not be empty".into()));
    }
    let mut policy = SandboxPolicy::for_workspace(workspace);
    policy.allow_network = allow_network;
    if let Some(ms) = args.timeout_ms {
        policy.timeout_ms = ms.clamp(500, 120_000);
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
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || (v4.octets()[0] == 169 && v4.octets()[1] == 254)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Fetch a public HTTP/HTTPS URL while denying SSRF targets (loopback, RFC1918, metadata IPs).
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
    let lower_host = host.to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".internal")
        || lower_host == "metadata.google.internal"
    {
        return Err(CoreError::Tool(format!(
            "SSRF_DENIED: private or loopback host '{host}' blocked"
        )));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(CoreError::Tool(format!(
                "SSRF_DENIED: private or loopback IP '{ip}' blocked"
            )));
        }
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    if let Ok(addrs) = tokio::net::lookup_host((host, port)).await {
        for addr in addrs {
            if is_blocked_ip(addr.ip()) {
                return Err(CoreError::Tool(format!(
                    "SSRF_DENIED: host '{host}' resolved to blocked IP {}",
                    addr.ip()
                )));
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| CoreError::Tool(e.to_string()))?;

    let resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| CoreError::Tool(format!("web_fetch failed: {e}")))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| CoreError::Tool(e.to_string()))?;
    let cap = args.max_bytes.clamp(1024, 256 * 1024);
    let truncated = bytes.len() > cap;
    let slice = if truncated { &bytes[..cap] } else { &bytes[..] };
    Ok(json!({
        "url": args.url,
        "status": status,
        "truncated": truncated,
        "body": String::from_utf8_lossy(slice),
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
            "http://169.254.169.254/latest/meta-data/",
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
