//! Host-owned `ScopedSandboxPort` adapter unifying local OS confinement
//! (`LocalSubprocessAdapter`) and hardened Docker execution (`DockerSubprocessAdapter`).
//!
//! Plugins NEVER instantiate `LocalSandboxRunner` or `DockerContainerRuntime`
//! directly; all execution flows through `ScopedHostApi::sandbox_exec` and
//! `ScopedHostApi::sandbox_availability` with Fail-Closed `"sandbox:exec"` checks.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::{SandboxMode, SubprocessPort, SubprocessRequest};
use agistack_runtime::{
    PrincipalContext, RuntimeError, RuntimeResult, SandboxAvailability, SandboxExecRequest,
    SandboxExecResult, ScopedSandboxPort,
};
use agistack_sandbox_docker::{DockerContainerRuntime, DockerSubprocessAdapter};
use agistack_sandbox_local::{os_confinement_available, LocalSubprocessAdapter};
use agistack_tools_builtin::{SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE};
use async_trait::async_trait;

/// Unified Host sandbox port supporting both local OS confinement and Docker containers.
pub struct HostScopedSandboxAdapter {
    default_workspace_root: PathBuf,
}

impl HostScopedSandboxAdapter {
    pub fn new(default_workspace_root: PathBuf) -> Self {
        Self {
            default_workspace_root,
        }
    }
}

#[async_trait]
impl ScopedSandboxPort for HostScopedSandboxAdapter {
    async fn exec(
        &self,
        _principal: &PrincipalContext,
        _plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        let workspace_root = request
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.default_workspace_root.to_string_lossy().into_owned());

        let sandbox_mode = request
            .sandbox_mode
            .as_deref()
            .and_then(SandboxMode::parse)
            .unwrap_or(SandboxMode::WorkspaceWrite);

        let backend = request
            .backend
            .as_deref()
            .and_then(SandboxBackendMode::parse)
            .unwrap_or(SandboxBackendMode::Local);

        let timeout_ms = request.timeout_ms.unwrap_or(30_000).clamp(500, 300_000);
        let max_output_bytes = request.max_output_bytes.unwrap_or(256 * 1024);

        let mut subproc_req = SubprocessRequest::new(request.command, request.args, workspace_root)
            .with_mode(sandbox_mode)
            .with_allow_network(request.allow_network)
            .with_timeout_ms(timeout_ms);
        subproc_req.max_output_bytes = max_output_bytes;
        subproc_req.writable_paths = request.writable_paths;
        subproc_req.env_allowlist = request.env_allowlist;
        subproc_req.extra_env = request.extra_env;
        if let Some(cwd) = request.cwd {
            subproc_req = subproc_req.with_cwd(cwd);
        }

        let out = match backend {
            SandboxBackendMode::Docker => {
                let image = request
                    .docker_image
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_DOCKER_SANDBOX_IMAGE);
                let runtime = DockerContainerRuntime::connect().await.map_err(|e| {
                    RuntimeError::Other(format!(
                        "docker sandbox launch failed (is Docker daemon running?): {e}"
                    ))
                })?;
                DockerSubprocessAdapter::new(Arc::new(runtime), image)
                    .run(subproc_req)
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?
            }
            SandboxBackendMode::Local => LocalSubprocessAdapter::new()
                .run(subproc_req)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?,
        };

        let denial = out
            .denial
            .as_ref()
            .and_then(|d| serde_json::to_value(d).ok());

        Ok(SandboxExecResult {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
            stdout_truncated: out.stdout_truncated,
            stderr_truncated: out.stderr_truncated,
            cancelled: out.cancelled,
            duration_ms: out.duration_ms,
            backend: Some(out.backend),
            denial,
        })
    }

    async fn availability(&self) -> RuntimeResult<SandboxAvailability> {
        let docker_available = DockerContainerRuntime::connect().await.is_ok();
        Ok(SandboxAvailability {
            os_confinement_available: os_confinement_available(),
            docker_available,
        })
    }
}
