//! Bounded `bollard` container exec implementation replacing raw `docker` CLI spawns.

use std::time::{Duration, Instant};

use agistack_core::ports::{CoreError, CoreResult};
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::{gerr, DockerContainerRuntime};

/// Specification for executing a command inside an already-running Docker container.
#[derive(Debug, Clone)]
pub struct DockerExecSpec {
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub working_dir: Option<String>,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub cancel: Option<CancellationToken>,
}

/// Bounded result of executing a command inside a running Docker container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
}

fn append_bounded(dst: &mut Vec<u8>, truncated: &mut bool, chunk: &[u8], limit: usize) {
    if dst.len() >= limit {
        if !chunk.is_empty() {
            *truncated = true;
        }
        return;
    }
    let remaining = limit - dst.len();
    if chunk.len() > remaining {
        dst.extend_from_slice(&chunk[..remaining]);
        *truncated = true;
    } else {
        dst.extend_from_slice(chunk);
    }
}

async fn wait_cancelled(cancel: Option<&CancellationToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

pub(crate) const EXEC_TOKEN_ENV_KEY: &str = "AGISTACK_EXEC_TOKEN";

const KILL_EXEC_SCRIPT: &str = concat!(
    "needle=\"AGISTACK_EXEC_TOKEN=$1\"\n",
    "pids=\"\"\n",
    "for p in /proc/[0-9]*; do\n",
    "  pid=\"${p#/proc/}\"\n",
    "  case \"$pid\" in ''|*[!0-9]*) continue ;; esac\n",
    "  [ \"$pid\" = \"1\" ] && continue\n",
    "  [ \"$pid\" = \"$$\" ] && continue\n",
    "  [ -r \"$p/environ\" ] || continue\n",
    "  if tr '\\000' '\\n' < \"$p/environ\" 2>/dev/null | ",
    "(while IFS= read -r kv || [ -n \"$kv\" ]; do [ \"$kv\" = \"$needle\" ] && exit 0; done; exit 1); then\n",
    "    pids=\"$pids $pid\"\n",
    "  fi\n",
    "done\n",
    "for k in $pids; do\n",
    "  kill -9 \"$k\" 2>/dev/null || true\n",
    "done\n",
);

pub(crate) fn build_exec_env(spec_env: &[(String, String)], exec_token: &str) -> Vec<String> {
    let mut env: Vec<String> = spec_env
        .iter()
        .filter(|(k, _)| k != EXEC_TOKEN_ENV_KEY)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    env.push(format!("{EXEC_TOKEN_ENV_KEY}={exec_token}"));
    env
}

pub(crate) fn build_kill_exec_cmd(exec_token: &str) -> Vec<String> {
    vec![
        "sh".into(),
        "-c".into(),
        KILL_EXEC_SCRIPT.into(),
        "_".into(),
        exec_token.to_string(),
    ]
}

impl DockerContainerRuntime {
    /// Execute a command inside a running container strictly through the Docker API (`bollard`)
    /// with wall-clock timeout, bounded stdout/stderr capture, cancellation support, and
    /// best-effort container-namespace runaway process cleanup on timeout/cancellation.
    pub async fn exec_in_container(
        &self,
        container_id: &str,
        spec: &DockerExecSpec,
    ) -> CoreResult<DockerExecOutput> {
        if spec.cmd.is_empty() {
            return Err(CoreError::Container(
                "docker exec command must not be empty".into(),
            ));
        }
        if spec
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Ok(DockerExecOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: true,
                duration_ms: 0,
            });
        }

        let started = Instant::now();
        let timeout_ms = spec.timeout_ms.max(100);
        let max_bytes = spec.max_output_bytes.max(1024);
        let exec_token = format!("agistack-exec-{}", uuid::Uuid::new_v4().simple());
        let env = build_exec_env(&spec.env, &exec_token);

        let created = self
            .docker
            .create_exec(
                container_id,
                CreateExecOptions::<String> {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    attach_stdin: Some(false),
                    tty: Some(false),
                    cmd: Some(spec.cmd.clone()),
                    env: Some(env),
                    working_dir: spec.working_dir.clone(),
                    ..Default::default()
                },
            )
            .await
            .map_err(gerr)?;

        let exec_id = created.id;
        let started_exec = self
            .docker
            .start_exec(
                &exec_id,
                Some(StartExecOptions {
                    detach: false,
                    tty: false,
                    output_capacity: None,
                }),
            )
            .await
            .map_err(gerr)?;

        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;
        let mut timed_out = false;
        let mut cancelled = false;

        if let StartExecResults::Attached { mut output, .. } = started_exec {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
            loop {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(spec.cancel.as_ref()) => {
                        cancelled = true;
                        break;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        timed_out = true;
                        break;
                    }
                    next = output.next() => {
                        match next {
                            Some(Ok(LogOutput::StdOut { message }))
                            | Some(Ok(LogOutput::Console { message })) => {
                                append_bounded(&mut stdout_buf, &mut stdout_truncated, &message, max_bytes);
                            }
                            Some(Ok(LogOutput::StdErr { message })) => {
                                append_bounded(&mut stderr_buf, &mut stderr_truncated, &message, max_bytes);
                            }
                            Some(Ok(LogOutput::StdIn { .. })) => {}
                            Some(Err(err)) => return Err(gerr(err)),
                            None => break,
                        }
                    }
                }
            }
            drop(output);
        }

        let exit_code = if timed_out || cancelled {
            self.kill_running_exec(container_id, &exec_token).await;
            if timed_out {
                124
            } else {
                -1
            }
        } else {
            self.poll_exec_exit_code(&exec_id).await?
        };

        Ok(DockerExecOutput {
            exit_code,
            stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
            stdout_truncated,
            stderr_truncated,
            timed_out,
            cancelled,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn poll_exec_exit_code(&self, exec_id: &str) -> CoreResult<i32> {
        for _ in 0..10 {
            let inspected = self.docker.inspect_exec(exec_id).await.map_err(gerr)?;
            if inspected.running != Some(true) {
                return Ok(inspected.exit_code.unwrap_or(-1) as i32);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let inspected = self.docker.inspect_exec(exec_id).await.map_err(gerr)?;
        Ok(inspected.exit_code.unwrap_or(-1) as i32)
    }

    /// Kill all container-namespace processes tagged with `exec_token` (skipping PID 1 and self)
    /// without reading Docker's host-namespace `ExecInspectResponse.pid`.
    async fn kill_running_exec(&self, container_id: &str, exec_token: &str) {
        let kill_fut = async {
            if let Ok(created) = self
                .docker
                .create_exec(
                    container_id,
                    CreateExecOptions::<String> {
                        attach_stdout: Some(false),
                        attach_stderr: Some(false),
                        attach_stdin: Some(false),
                        tty: Some(false),
                        cmd: Some(build_kill_exec_cmd(exec_token)),
                        env: None,
                        ..Default::default()
                    },
                )
                .await
            {
                let _ = self
                    .docker
                    .start_exec(
                        &created.id,
                        Some(StartExecOptions {
                            detach: true,
                            tty: false,
                            output_capacity: None,
                        }),
                    )
                    .await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), kill_fut).await;
    }
}

#[cfg(test)]
#[path = "exec_tests.rs"]
mod tests;
