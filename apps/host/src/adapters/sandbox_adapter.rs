//! Host-owned `ScopedSandboxPort` adapter unifying local OS confinement
//! (`LocalSubprocessAdapter`) and hardened Docker execution (`DockerSubprocessAdapter`).
//!
//! Plugins NEVER instantiate `LocalSandboxRunner` or `DockerContainerRuntime`
//! directly. One-shot jobs use `sandbox:exec`. Interactive endpoints use
//! `sandbox:duplex`, a plugin-scoped administrator registry and live identity checks.

mod duplex;

use agistack_runtime::{
    sandbox_duplex::{SandboxEndpoint, SandboxOpen, SandboxSession},
    ScopedHostApi,
};
use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::{SandboxMode, SubprocessPort, SubprocessRequest};
use agistack_runtime::{
    PrincipalContext, RuntimeError, RuntimeResult, SandboxAvailability, SandboxExecRequest,
    SandboxExecResult, ScopedSandboxPort,
};
use agistack_sandbox_docker::{
    DockerContainerRuntime, DockerHardeningPolicy, DockerSubprocessAdapter,
};
use agistack_sandbox_local::{os_confinement_available, LocalSubprocessAdapter};
use agistack_tools_builtin::SandboxBackendMode;
#[cfg(test)]
use agistack_tools_builtin::DEFAULT_DOCKER_SANDBOX_IMAGE;
use async_trait::async_trait;

/// Host-enforced sandbox policy derived from `profiles/*.yaml`.
#[derive(Debug, Clone)]
pub struct HostSandboxConfig {
    /// Plugin IDs and their administrator-configured endpoint environment variables.
    pub endpoint_sources: &'static [(&'static str, &'static str)],
    pub default_workspace_root: PathBuf,
    pub default_backend: SandboxBackendMode,
    pub forbid_local_backend: bool,
    pub default_docker_image: String,
    pub default_timeout_ms: u64,
    pub default_max_output_bytes: usize,
    pub docker_hardening: DockerHardeningPolicy,
}

#[cfg(test)]
impl HostSandboxConfig {
    pub fn local_default(default_workspace_root: PathBuf) -> Self {
        Self {
            endpoint_sources: &[],
            default_workspace_root,
            default_backend: SandboxBackendMode::Local,
            forbid_local_backend: false,
            default_docker_image: DEFAULT_DOCKER_SANDBOX_IMAGE.to_string(),
            default_timeout_ms: 30_000,
            default_max_output_bytes: 256 * 1024,
            docker_hardening: DockerHardeningPolicy::default(),
        }
    }
}

/// Unified Host sandbox port supporting both local OS confinement and hardened Docker containers.
pub struct HostScopedSandboxAdapter {
    endpoints: duplex::Catalog,
    config: HostSandboxConfig,
}

impl HostScopedSandboxAdapter {
    #[cfg(test)]
    pub fn new(default_workspace_root: PathBuf) -> Self {
        Self::with_config(HostSandboxConfig::local_default(default_workspace_root))
    }

    #[cfg(test)]
    pub fn with_endpoints(mut self, plugin: &str, raw: &str) -> Self {
        self.endpoints = duplex::Catalog::fixture(plugin, raw);
        self
    }

    pub fn with_config(config: HostSandboxConfig) -> Self {
        Self {
            endpoints: duplex::Catalog::from_env(config.endpoint_sources),
            config,
        }
    }
}

#[async_trait]
impl ScopedSandboxPort for HostScopedSandboxAdapter {
    async fn endpoints(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<SandboxEndpoint>> {
        self.endpoints
            .list(host, principal, self.config.forbid_local_backend)
            .await
    }

    async fn open(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        req: SandboxOpen,
    ) -> RuntimeResult<Box<dyn SandboxSession>> {
        self.endpoints
            .open(
                host,
                principal,
                req,
                self.config.forbid_local_backend,
                &self.config.docker_hardening,
            )
            .await
    }

    async fn exec(
        &self,
        _principal: &PrincipalContext,
        plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        // A trailing space can distinguish two directories. Preserve the
        // authorized path verbatim when forwarding it to the sandbox.
        let workspace_root = request
            .workspace_root
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                self.config
                    .default_workspace_root
                    .to_string_lossy()
                    .into_owned()
            });

        let sandbox_mode = request
            .sandbox_mode
            .as_deref()
            .and_then(SandboxMode::parse)
            .unwrap_or(SandboxMode::WorkspaceWrite);

        let backend = match request
            .backend
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => SandboxBackendMode::parse(raw)
                .ok_or_else(|| RuntimeError::Other(format!("unknown sandbox backend '{raw}'")))?,
            None => self.config.default_backend,
        };

        if backend == SandboxBackendMode::Local && self.config.forbid_local_backend {
            return Err(RuntimeError::PermissionDenied {
                plugin: plugin_id.to_string(),
                capability: "sandbox:local".into(),
                reason: "local OS sandbox backend is forbidden in cloud profile; hardened docker sandbox is required"
                    .into(),
            });
        }

        let timeout_ms = request
            .timeout_ms
            .unwrap_or(self.config.default_timeout_ms)
            .clamp(500, 300_000);
        let max_output_bytes = request
            .max_output_bytes
            .unwrap_or(self.config.default_max_output_bytes)
            .clamp(1024, 4 * 1024 * 1024);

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
                    .unwrap_or(self.config.default_docker_image.as_str());
                let runtime = DockerContainerRuntime::connect()
                    .await
                    .map_err(|e| {
                        RuntimeError::Other(format!(
                            "docker sandbox launch failed (fail-closed; no local fallback): {e}"
                        ))
                    })?
                    .with_hardening(self.config.docker_hardening.clone());
                DockerSubprocessAdapter::new(Arc::new(runtime), image)
                    .with_hardening(self.config.docker_hardening.clone())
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

    async fn docker_image_available(&self, image: &str) -> RuntimeResult<bool> {
        let image = match image.trim() {
            "" => &self.config.default_docker_image,
            image => image,
        };
        let ready = async {
            let runtime = DockerContainerRuntime::connect().await?;
            runtime.has_image(image).await
        };
        Ok(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(1), ready).await,
            Ok(Ok(true))
        ))
    }

    async fn availability(&self) -> RuntimeResult<SandboxAvailability> {
        let docker_available = DockerContainerRuntime::connect().await.is_ok();
        Ok(SandboxAvailability {
            os_confinement_available: if self.config.forbid_local_backend {
                false
            } else {
                os_confinement_available()
            },
            docker_available,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cloud_sandbox_adapter_forbids_local_backend_fail_closed() {
        let ws = tempfile::tempdir().unwrap();
        let adapter = HostScopedSandboxAdapter::with_config(HostSandboxConfig {
            endpoint_sources: &[],
            default_workspace_root: ws.path().to_path_buf(),
            default_backend: SandboxBackendMode::Docker,
            forbid_local_backend: true,
            default_docker_image: "agistack/execd:latest".into(),
            default_timeout_ms: 30_000,
            default_max_output_bytes: 262_144,
            docker_hardening: DockerHardeningPolicy::default(),
        });

        let req = SandboxExecRequest {
            command: "sh".into(),
            args: vec!["-c".into(), "echo hi".into()],
            workspace_root: None,
            cwd: None,
            sandbox_mode: None,
            backend: Some("local".into()),
            docker_image: None,
            allow_network: false,
            timeout_ms: None,
            max_output_bytes: None,
            writable_paths: vec![],
            env_allowlist: vec![],
            extra_env: Default::default(),
        };
        let err = adapter
            .exec(&PrincipalContext::system(), "agistack.tools-workspace", req)
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PermissionDenied { .. }));
        assert!(err.to_string().contains("forbidden in cloud profile"));
    }
}
