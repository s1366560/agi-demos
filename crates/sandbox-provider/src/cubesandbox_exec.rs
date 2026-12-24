//! CubeSandbox `envd` process execution (`/process.Process/Start`) with bounded streaming
//! output, wall-clock deadline enforcement, and remote `SIGNAL_SIGKILL` cleanup on timeout.

use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult};
use serde_json::json;

use super::CubeSandboxProvider;
use crate::cubesandbox_config::build_shell_command;
use crate::cubesandbox_http::{
    classify_cube_http_error, cube_exec_connect_timeout, prepare_cube_streaming_request,
    read_bounded_err_text, send_envd_kill_signal, stream_and_parse_envd_process, EnvdStreamOutcome,
    DEFAULT_CUBE_MAX_OUTPUT_BYTES,
};
use crate::provider::{now_ms, SandboxProviderError, SandboxProviderResult};

impl CubeSandboxProvider {
    pub(super) async fn envd_exec(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let cfg = self.config();
        let inst = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let (envd_base, virtual_host) = self.envd_route(&cfg, sandbox_id, None);
        let headers = self.envd_headers(&cfg, &virtual_host, inst.access_token.as_deref())?;
        let shell_cmd = build_shell_command(&req);
        let cwd = req
            .cwd
            .as_deref()
            .map(|c| self.normalize_sandbox_path(&cfg, c))
            .unwrap_or_else(|| inst.workdir.clone());
        let timeout_ms = req.timeout_ms.unwrap_or(30_000).clamp(500, 300_000);
        let max_output_bytes = req
            .max_output_bytes
            .unwrap_or(DEFAULT_CUBE_MAX_OUTPUT_BYTES)
            .clamp(1024, 4 * 1024 * 1024);
        let exec_tag = format!("agistack-exec-{}", uuid::Uuid::new_v4().simple());
        let started = now_ms();

        let body = json!({
            "process": {
                "cmd": "/bin/bash",
                "args": ["-l", "-c", shell_cmd],
                "envs": req.extra_env,
                "cwd": cwd,
            },
            "tag": exec_tag,
            "user": cfg.process_user,
        });

        let url = format!("{}/process.Process/Start", envd_base.trim_end_matches('/'));
        let connect_timeout = cube_exec_connect_timeout(timeout_ms);
        let (client, validated_url) = prepare_cube_streaming_request(
            &url,
            connect_timeout,
            max_output_bytes.saturating_mul(3),
        )
        .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);

        let send_res = tokio::time::timeout_at(
            deadline,
            client
                .post(validated_url)
                .headers(headers.clone())
                .json(&body)
                .send(),
        )
        .await;

        let resp = match send_res {
            Err(_) => {
                send_envd_kill_signal(&envd_base, &headers, None, &exec_tag).await;
                return Ok(SandboxExecResult {
                    exit_code: 124,
                    stdout: String::new(),
                    stderr: format!("command timed out after {timeout_ms}ms"),
                    timed_out: true,
                    duration_ms: now_ms().saturating_sub(started),
                    backend: Some(self.provider_id.clone()),
                    ..Default::default()
                });
            }
            Ok(Err(e)) => {
                return Err(SandboxProviderError::Transport(e.to_string()));
            }
            Ok(Ok(r)) => r,
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                "envd process start failed",
                status,
                Some(&err_body),
            ));
        }

        match stream_and_parse_envd_process(resp, deadline, max_output_bytes).await {
            EnvdStreamOutcome::Completed(parsed) => Ok(SandboxExecResult {
                exit_code: parsed.exit_code,
                stdout: parsed.stdout,
                stderr: parsed.stderr,
                timed_out: false,
                stdout_truncated: parsed.stdout_truncated,
                stderr_truncated: parsed.stderr_truncated,
                cancelled: false,
                duration_ms: now_ms().saturating_sub(started),
                backend: Some(self.provider_id.clone()),
                denial: None,
            }),
            EnvdStreamOutcome::TimedOut { observed_pid } => {
                send_envd_kill_signal(&envd_base, &headers, observed_pid, &exec_tag).await;
                Ok(SandboxExecResult {
                    exit_code: 124,
                    stdout: String::new(),
                    stderr: format!("command timed out after {timeout_ms}ms"),
                    timed_out: true,
                    duration_ms: now_ms().saturating_sub(started),
                    backend: Some(self.provider_id.clone()),
                    ..Default::default()
                })
            }
            EnvdStreamOutcome::Transport(msg) => Err(SandboxProviderError::Transport(msg)),
        }
    }
}
