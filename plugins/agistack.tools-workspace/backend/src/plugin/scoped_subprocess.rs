//! Bridges `agistack_core::SubprocessPort` strictly onto `ScopedHostApi::sandbox_exec`.
//!
//! Ensures every `bash` and `worktree` invocation inside `agistack.tools-workspace`
//! executes through the Host's Fail-Closed `"sandbox:exec"` capability gate.

use agistack_core::ports::{CoreError, CoreResult};
use agistack_core::{SubprocessOutput, SubprocessPort, SubprocessRequest};
use agistack_plugin_sdk::native::{PrincipalContext, SandboxExecRequest, ScopedHostApi};
use async_trait::async_trait;

pub struct ScopedHostSubprocessAdapter {
    host: ScopedHostApi,
    principal: PrincipalContext,
    backend: String,
    docker_image: String,
    session_id: Option<String>,
}

impl ScopedHostSubprocessAdapter {
    pub fn new(
        host: ScopedHostApi,
        principal: PrincipalContext,
        backend: impl Into<String>,
        docker_image: impl Into<String>,
    ) -> Self {
        Self {
            host,
            principal,
            backend: backend.into(),
            docker_image: docker_image.into(),
            session_id: None,
        }
    }

    pub fn with_session_id(mut self, session_id: Option<String>) -> Self {
        self.session_id = session_id;
        self
    }
}

#[async_trait]
impl SubprocessPort for ScopedHostSubprocessAdapter {
    async fn run(&self, spec: SubprocessRequest) -> CoreResult<SubprocessOutput> {
        let req = SandboxExecRequest {
            command: spec.program,
            args: spec.args,
            cwd: spec.cwd,
            timeout_ms: Some(spec.timeout_ms),
            allow_network: spec.allow_network,
            workspace_root: Some(spec.workspace_root),
            sandbox_mode: Some(spec.mode.as_str().to_string()),
            backend: Some(self.backend.clone()),
            docker_image: Some(self.docker_image.clone()),
            max_output_bytes: Some(spec.max_output_bytes),
            writable_paths: spec.writable_paths,
            env_allowlist: spec.env_allowlist,
            extra_env: spec.extra_env,
            session_id: self.session_id.clone(),
            sandbox_id: None,
            provider: None,
            template: None,
        };

        let res = self
            .host
            .sandbox_exec(&self.principal, req)
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if let Some(stripped) = msg.strip_prefix("SANDBOX_REJECTED: ") {
                    CoreError::ToolRejected(stripped.to_string())
                } else if let Some(stripped) = msg.strip_prefix("runtime error: SANDBOX_REJECTED: ")
                {
                    CoreError::ToolRejected(stripped.to_string())
                } else {
                    CoreError::Tool(msg)
                }
            })?;

        let denial = res.denial.and_then(|v| serde_json::from_value(v).ok());

        Ok(SubprocessOutput {
            exit_code: res.exit_code,
            stdout: res.stdout,
            stderr: res.stderr,
            timed_out: res.timed_out,
            stdout_truncated: res.stdout_truncated,
            stderr_truncated: res.stderr_truncated,
            cancelled: res.cancelled,
            duration_ms: res.duration_ms,
            backend: res.backend.unwrap_or_else(|| self.backend.clone()),
            denial,
        })
    }
}
