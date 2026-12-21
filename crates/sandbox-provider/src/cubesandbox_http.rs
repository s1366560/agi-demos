//! SSRF-validated HTTP transport (`agistack-net-guard`), bounded streaming `envd`
//! process reader, HTTP outage classification, and remote `SendSignal` kill helper
//! for `CubeSandboxProvider`.

use std::time::Duration;

use agistack_net_guard::url;
use agistack_net_guard::{
    read_response_bytes_truncated, validate_url_static, NetGuardError, NetGuardPolicy,
    ValidatedHttpClient,
};
use reqwest::header::HeaderMap;
use serde_json::json;

#[cfg(test)]
pub(crate) use crate::cubesandbox_parse::parse_envd_process_response_bounded;
use crate::cubesandbox_parse::{
    append_rolling_tail, consume_ndjson_line, extract_unescaped_tail_exit_code,
    parse_envd_process_response_bounded as parse_bounded_body, scan_pid_from_lines,
    NdjsonStreamState, ParsedEnvdExec,
};
use crate::provider::{SandboxProviderError, SandboxProviderResult};

pub(crate) const CUBE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const DEFAULT_CUBE_MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub(crate) const MAX_CUBE_JSON_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_CUBE_FILE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_CUBE_ERR_BYTES: usize = 16 * 1024;
const MAX_CUBE_WIRE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_STREAM_DRAIN_BYTES: usize = 64 * 1024 * 1024;
const UNARY_TAIL_BYTES: usize = 4096;

pub(crate) enum EnvdStreamOutcome {
    Completed(ParsedEnvdExec),
    TimedOut { observed_pid: Option<u32> },
    Transport(String),
}

/// Ensure TCP/TLS connect timeout always expires strictly before `exec_timeout_ms`
/// (minimum `timeout_ms` is 500ms -> 250ms connect timeout, leaving a 250ms margin)
/// while remaining capped at [`CUBE_CONNECT_TIMEOUT`] (3s).
pub(crate) fn cube_exec_connect_timeout(exec_timeout_ms: u64) -> Duration {
    CUBE_CONNECT_TIMEOUT.min(Duration::from_millis((exec_timeout_ms / 2).max(200)))
}

pub(crate) fn is_cube_outage_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

pub(crate) fn classify_cube_http_error(
    provider_id: &str,
    op: &str,
    status: reqwest::StatusCode,
    detail: Option<&str>,
) -> SandboxProviderError {
    let msg = match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(body) => format!("{op} ({status}): {body}"),
        None => format!("{op} ({status})"),
    };
    if is_cube_outage_status(status) {
        SandboxProviderError::Unavailable(provider_id.to_string(), msg)
    } else {
        SandboxProviderError::Execution(msg)
    }
}

/// Build the per-request [`NetGuardPolicy`] for CubeSandbox control-plane and `envd` traffic.
/// Always blocks cloud metadata/special IPs, HTTP redirects, and system proxies while inheriting
/// loopback/private IP rules from the live Host global network policy.
pub(crate) fn cube_net_guard_policy(
    timeout: Duration,
    max_response_bytes: usize,
) -> NetGuardPolicy {
    NetGuardPolicy::global()
        .with_allow_special_ips(false)
        .with_follow_redirects(false)
        .with_allow_system_proxy(false)
        .with_connect_timeout(CUBE_CONNECT_TIMEOUT)
        .with_timeout(timeout)
        .with_max_response_bytes(max_response_bytes)
}

/// Static constructor validation rejecting disallowed schemes and cloud metadata/special IPs
/// while still allowing loopback/private endpoints to construct cleanly during Cloud boot.
pub(crate) fn validate_cube_endpoint_static(raw_url: &str) -> SandboxProviderResult<()> {
    let policy = NetGuardPolicy::strict()
        .with_allow_loopback(true)
        .with_allow_private_ips(true)
        .with_allow_special_ips(false)
        .with_follow_redirects(false)
        .with_allow_system_proxy(false);
    validate_url_static(raw_url, &policy)
        .map(|_| ())
        .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))
}

pub(crate) fn map_net_guard_err(err: NetGuardError) -> SandboxProviderError {
    SandboxProviderError::Transport(err.to_string())
}

pub(crate) async fn prepare_cube_request(
    url: &str,
    timeout: Duration,
    max_response_bytes: usize,
) -> SandboxProviderResult<(reqwest::Client, url::Url)> {
    let policy = cube_net_guard_policy(timeout, max_response_bytes);
    ValidatedHttpClient::new(policy)
        .prepare_url(url)
        .await
        .map_err(map_net_guard_err)
}

pub(crate) async fn prepare_cube_streaming_request(
    url: &str,
    connect_timeout: Duration,
    max_response_bytes: usize,
) -> SandboxProviderResult<(reqwest::Client, url::Url)> {
    let policy = cube_net_guard_policy(Duration::from_secs(300), max_response_bytes)
        .with_connect_timeout(connect_timeout);
    ValidatedHttpClient::new(policy)
        .prepare_streaming_url(url)
        .await
        .map_err(map_net_guard_err)
}

pub(crate) async fn read_bounded_err_text(resp: reqwest::Response) -> String {
    match read_response_bytes_truncated(resp, MAX_CUBE_ERR_BYTES).await {
        Ok(body) => String::from_utf8_lossy(&body.bytes).into_owned(),
        Err(_) => String::new(),
    }
}

/// Stream an `envd` `/process.Process/Start` HTTP response with a hard wall-clock deadline and
/// bounded in-memory buffers (`<= max_output_bytes`), incrementally parsing NDJSON frames so
/// `start.pid` and terminal `end.exitCode` are preserved even on oversized output.
pub(crate) async fn stream_and_parse_envd_process(
    mut resp: reqwest::Response,
    deadline: tokio::time::Instant,
    max_output_bytes: usize,
) -> EnvdStreamOutcome {
    let max_output_bytes = max_output_bytes.max(1024);
    let unary_wire_limit = max_output_bytes
        .saturating_mul(3)
        .saturating_add(64 * 1024)
        .min(MAX_CUBE_WIRE_BYTES);
    let max_ndjson_line_bytes = max_output_bytes
        .saturating_mul(2)
        .saturating_add(64 * 1024)
        .min(4 * 1024 * 1024);

    let mut ndjson_mode = false;
    let mut ndjson_state = NdjsonStreamState::default();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut line_overflowing = false;

    let mut unary_prefix = Vec::with_capacity(unary_wire_limit.min(64 * 1024));
    let mut unary_wire_truncated = false;
    let mut unary_tail: Vec<u8> = Vec::new();
    let mut total_bytes_read: usize = 0;
    let mut stream_cap_hit = false;

    loop {
        match tokio::time::timeout_at(deadline, resp.chunk()).await {
            Err(_) => {
                let pid = ndjson_state
                    .observed_pid
                    .or_else(|| scan_pid_from_lines(&line_buf));
                return EnvdStreamOutcome::TimedOut { observed_pid: pid };
            }
            Ok(Err(err)) => return EnvdStreamOutcome::Transport(err.to_string()),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => {
                let remaining_total = MAX_TOTAL_STREAM_DRAIN_BYTES.saturating_sub(total_bytes_read);
                let slice: &[u8] = if chunk.len() > remaining_total {
                    stream_cap_hit = true;
                    &chunk[..remaining_total]
                } else {
                    &chunk[..]
                };
                total_bytes_read = total_bytes_read.saturating_add(slice.len());

                if !ndjson_mode {
                    if !unary_wire_truncated {
                        let rem = unary_wire_limit.saturating_sub(unary_prefix.len());
                        if slice.len() > rem {
                            unary_prefix.extend_from_slice(&slice[..rem]);
                            unary_wire_truncated = true;
                            append_rolling_tail(&mut unary_tail, &slice[rem..], UNARY_TAIL_BYTES);
                        } else {
                            unary_prefix.extend_from_slice(slice);
                        }
                    } else {
                        append_rolling_tail(&mut unary_tail, slice, UNARY_TAIL_BYTES);
                    }
                }

                for &b in slice {
                    if b == b'\n' {
                        consume_ndjson_line(
                            &line_buf,
                            line_overflowing,
                            &mut ndjson_state,
                            max_output_bytes,
                        );
                        if ndjson_state.parsed_any && !ndjson_mode {
                            ndjson_mode = true;
                            unary_prefix.clear();
                            unary_prefix.shrink_to_fit();
                            unary_tail.clear();
                            unary_tail.shrink_to_fit();
                        }
                        line_buf.clear();
                        line_overflowing = false;
                    } else if !line_overflowing {
                        if line_buf.len() < max_ndjson_line_bytes {
                            line_buf.push(b);
                        } else {
                            line_overflowing = true;
                        }
                    }
                }

                if stream_cap_hit {
                    break;
                }
            }
        }
    }

    if !line_buf.is_empty() {
        consume_ndjson_line(
            &line_buf,
            line_overflowing,
            &mut ndjson_state,
            max_output_bytes,
        );
        if ndjson_state.parsed_any {
            ndjson_mode = true;
        }
    }

    if ndjson_mode {
        let exit_code = if stream_cap_hit && !ndjson_state.saw_end {
            ndjson_state.stdout_truncated = true;
            ndjson_state.stderr_truncated = true;
            ndjson_state.exit_code.unwrap_or(-1)
        } else {
            ndjson_state.exit_code.unwrap_or(0)
        };
        return EnvdStreamOutcome::Completed(ParsedEnvdExec {
            exit_code,
            stdout: ndjson_state.stdout,
            stderr: ndjson_state.stderr,
            stdout_truncated: ndjson_state.stdout_truncated,
            stderr_truncated: ndjson_state.stderr_truncated,
        });
    }

    let mut parsed = parse_bounded_body(
        &unary_prefix,
        unary_wire_truncated || stream_cap_hit,
        max_output_bytes,
    );
    if unary_wire_truncated && !stream_cap_hit && parsed.exit_code == -1 {
        if let Some(code) = extract_unescaped_tail_exit_code(&unary_tail) {
            parsed.exit_code = code;
        }
    }
    EnvdStreamOutcome::Completed(parsed)
}

/// Best-effort remote `SIGNAL_SIGKILL` to `envd` on exec timeout using either the observed PID
/// or the per-execution `tag` sent in `process.Process/Start`.
pub(crate) async fn send_envd_kill_signal(
    envd_base: &str,
    headers: &HeaderMap,
    observed_pid: Option<u32>,
    tag: &str,
) {
    let url = format!(
        "{}/process.Process/SendSignal",
        envd_base.trim_end_matches('/')
    );
    let Ok((client, validated_url)) =
        prepare_cube_request(&url, Duration::from_secs(2), MAX_CUBE_ERR_BYTES).await
    else {
        return;
    };
    let process_selector = match observed_pid {
        Some(pid) => json!({ "pid": pid }),
        None => json!({ "tag": tag }),
    };
    let payload = json!({
        "process": process_selector,
        "signal": "SIGNAL_SIGKILL",
    });
    let _ = client
        .post(validated_url)
        .headers(headers.clone())
        .json(&payload)
        .send()
        .await;
}
