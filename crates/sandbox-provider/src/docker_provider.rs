//! Hardened Docker [`CloudSandboxProvider`] wrapping `agistack-sandbox-docker`.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::ports_container::{ContainerRuntime, ContainerSpec};
use agistack_runtime::{
    SandboxExecRequest, SandboxExecResult, SandboxFsEntry, SandboxFsOp, SandboxFsRequest,
    SandboxFsResult,
};
use agistack_sandbox_docker::{DockerContainerRuntime, DockerHardeningPolicy};
use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockerCloudSandboxConfig {
    pub image: String,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    #[serde(default)]
    pub hardening: DockerHardeningPolicy,
}

fn default_workdir() -> String {
    "/workspace".into()
}

impl Default for DockerCloudSandboxConfig {
    fn default() -> Self {
        Self {
            image: "agistack/execd:latest".into(),
            allow_network: false,
            workdir: default_workdir(),
            hardening: DockerHardeningPolicy::default(),
        }
    }
}

/// Hardened per-session Docker container sandbox provider.
pub struct DockerCloudSandboxProvider {
    config: DockerCloudSandboxConfig,
    instances: Arc<RwLock<BTreeMap<String, SandboxInstance>>>,
}

impl DockerCloudSandboxProvider {
    pub fn new(config: DockerCloudSandboxConfig) -> Self {
        Self {
            config,
            instances: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    async fn connect_runtime(&self) -> SandboxProviderResult<DockerContainerRuntime> {
        DockerContainerRuntime::connect()
            .await
            .map(|rt| rt.with_hardening(self.config.hardening.clone()))
            .map_err(|e| {
                SandboxProviderError::Unavailable(
                    "docker".into(),
                    format!("docker daemon error: {e}"),
                )
            })
    }

    async fn docker_exec_raw(
        container_id: &str,
        cwd: &str,
        command: &str,
        args: &[String],
        extra_env: &BTreeMap<String, String>,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let started = now_ms();
        let mut cmd = tokio::process::Command::new("docker");
        cmd.arg("exec").arg("-w").arg(cwd);
        for (k, v) in extra_env {
            cmd.arg("-e").arg(format!("{k}={v}"));
        }
        cmd.arg(container_id).arg(command).args(args);
        let output = cmd
            .output()
            .await
            .map_err(|e| SandboxProviderError::Execution(format!("docker exec failed: {e}")))?;
        let duration_ms = now_ms().saturating_sub(started);
        Ok(SandboxExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            cancelled: false,
            duration_ms,
            backend: Some("docker".into()),
            denial: None,
        })
    }

    fn normalize_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." {
            return self.config.workdir.clone();
        }
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!(
                "{}/{}",
                self.config.workdir.trim_end_matches('/'),
                trimmed.trim_start_matches("./")
            )
        }
    }
}

#[async_trait]
impl CloudSandboxProvider for DockerCloudSandboxProvider {
    fn provider_id(&self) -> &str {
        "docker"
    }

    fn display_name(&self) -> &str {
        "Docker (Hardened Container)"
    }

    fn capabilities(&self) -> SandboxProviderCapabilities {
        SandboxProviderCapabilities {
            hardware_isolated: false,
            supports_pause_resume: false,
            supports_snapshots: false,
            supports_remote_fs: true,
            supports_egress_policy: false,
            supports_persistent_session: true,
        }
    }

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        let started = now_ms();
        let res = self.connect_runtime().await;
        let latency_ms = now_ms().saturating_sub(started);
        match res {
            Ok(_) => Ok(ProviderHealth {
                provider_id: "docker".into(),
                healthy: true,
                latency_ms,
                message: format!("Docker daemon reachable (image: {})", self.config.image),
            }),
            Err(e) => Ok(ProviderHealth {
                provider_id: "docker".into(),
                healthy: false,
                latency_ms,
                message: e.to_string(),
            }),
        }
    }

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        let runtime = self.connect_runtime().await?;
        let image = spec
            .template_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.config.image.clone());
        let name = format!(
            "agistack-sbx-{}",
            &Uuid::new_v4().simple().to_string()[..12]
        );
        let workdir = spec.workdir.unwrap_or_else(|| self.config.workdir.clone());

        let labels = vec![
            ("agistack.managed".into(), "true".into()),
            ("agistack.tenant_id".into(), spec.tenant_id.clone()),
            ("agistack.session_id".into(), spec.session_id.clone()),
            ("agistack.sandbox_name".into(), name),
        ];

        let container_spec = ContainerSpec {
            image: image.clone(),
            cmd: Some(vec![
                "sh".into(),
                "-c".into(),
                format!("mkdir -p {} && sleep infinity", workdir),
            ]),
            env: spec.env_vars.into_iter().collect(),
            labels,
            ports: Vec::new(),
            shm_size_bytes: None,
            seccomp_profile: None,
            named_volumes: Vec::new(),
        };

        let container_id = runtime
            .create(&container_spec)
            .await
            .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
        runtime
            .start(&container_id)
            .await
            .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;

        let now = now_ms();
        let instance = SandboxInstance {
            sandbox_id: container_id.clone(),
            provider_id: "docker".into(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: image,
            state: SandboxState::Running,
            workdir,
            access_token: None,
            endpoint: Some(format!("docker://{container_id}")),
            created_at_ms: now,
            last_used_at_ms: now,
        };
        if let Ok(mut guard) = self.instances.write() {
            guard.insert(container_id, instance.clone());
        }
        Ok(instance)
    }

    async fn get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        Ok(self
            .instances
            .read()
            .ok()
            .and_then(|g| g.get(sandbox_id).cloned()))
    }

    async fn destroy_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let runtime = self.connect_runtime().await?;
        let _ = runtime.stop(sandbox_id).await;
        let _ = runtime.remove(sandbox_id).await;
        if let Ok(mut guard) = self.instances.write() {
            guard.remove(sandbox_id);
        }
        Ok(())
    }

    async fn list_sandboxes(
        &self,
        tenant_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<SandboxInstance>> {
        let guard = self
            .instances
            .read()
            .map_err(|_| SandboxProviderError::Execution("instances lock poisoned".into()))?;
        Ok(guard
            .values()
            .filter(|i| tenant_id.is_none_or(|t| i.tenant_id == t))
            .cloned()
            .collect())
    }

    async fn exec(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let cwd = req
            .cwd
            .as_deref()
            .map(|c| self.normalize_path(c))
            .unwrap_or_else(|| self.config.workdir.clone());
        Self::docker_exec_raw(sandbox_id, &cwd, &req.command, &req.args, &req.extra_env).await
    }

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let path = self.normalize_path(&req.path);
        let empty_env = BTreeMap::new();
        match req.op {
            SandboxFsOp::Exists | SandboxFsOp::Stat => {
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &[
                        "-c".into(),
                        "if [ -d \"$1\" ]; then echo dir; elif [ -f \"$1\" ]; then echo file; stat -c '%s %Y' \"$1\" 2>/dev/null || echo '0 0'; else echo missing; fi".into(),
                        "_".into(),
                        path,
                    ],
                    &empty_env,
                )
                .await?;
                let mut lines = res.stdout.lines();
                match lines.next().unwrap_or("missing").trim() {
                    "dir" => Ok(SandboxFsResult {
                        ok: true,
                        exists: true,
                        is_dir: true,
                        ..Default::default()
                    }),
                    "file" => {
                        let meta_line = lines.next().unwrap_or("0 0");
                        let mut parts = meta_line.split_whitespace();
                        let size_bytes = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                        let mtime_s: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                        Ok(SandboxFsResult {
                            ok: true,
                            exists: true,
                            is_dir: false,
                            size_bytes,
                            modified_ms: mtime_s.saturating_mul(1000),
                            ..Default::default()
                        })
                    }
                    _ => Ok(SandboxFsResult {
                        ok: true,
                        exists: false,
                        ..Default::default()
                    }),
                }
            }
            SandboxFsOp::ReadFile => {
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &[
                        "-c".into(),
                        "base64 \"$1\" | tr -d '\\n'".into(),
                        "_".into(),
                        path.clone(),
                    ],
                    &empty_env,
                )
                .await?;
                if res.exit_code != 0 {
                    return Ok(SandboxFsResult {
                        ok: false,
                        exists: false,
                        error: Some(res.stderr),
                        ..Default::default()
                    });
                }
                let decoded_len = base64::engine::general_purpose::STANDARD
                    .decode(res.stdout.trim())
                    .map(|b| b.len() as u64)
                    .unwrap_or(0);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: decoded_len,
                    content_base64: Some(res.stdout.trim().to_string()),
                    ..Default::default()
                })
            }
            SandboxFsOp::WriteFile => {
                let b64 = req.content_base64.unwrap_or_default();
                let mut env = BTreeMap::new();
                env.insert("AGISTACK_B64".into(), b64.clone());
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &[
                        "-c".into(),
                        "mkdir -p \"$(dirname \"$1\")\" && printf '%s' \"$AGISTACK_B64\" | base64 -d > \"$1\"".into(),
                        "_".into(),
                        path,
                    ],
                    &env,
                )
                .await?;
                if res.exit_code != 0 {
                    return Err(SandboxProviderError::Execution(res.stderr));
                }
                let size_bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map(|b| b.len() as u64)
                    .unwrap_or(0);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes,
                    ..Default::default()
                })
            }
            SandboxFsOp::Mkdir => {
                let flag = if req.recursive { "-p" } else { "" };
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &[
                        "-c".into(),
                        format!("mkdir {flag} \"$1\""),
                        "_".into(),
                        path,
                    ],
                    &empty_env,
                )
                .await?;
                if res.exit_code != 0 {
                    return Err(SandboxProviderError::Execution(res.stderr));
                }
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    ..Default::default()
                })
            }
            SandboxFsOp::Delete => {
                let flag = if req.recursive { "-rf" } else { "-f" };
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &["-c".into(), format!("rm {flag} \"$1\""), "_".into(), path],
                    &empty_env,
                )
                .await?;
                if res.exit_code != 0 {
                    return Err(SandboxProviderError::Execution(res.stderr));
                }
                Ok(SandboxFsResult {
                    ok: true,
                    exists: false,
                    ..Default::default()
                })
            }
            SandboxFsOp::ListDir => {
                let res = Self::docker_exec_raw(
                    sandbox_id,
                    &self.config.workdir,
                    "sh",
                    &[
                        "-c".into(),
                        "for f in \"$1\"/* \"$1\"/.*; do [ -e \"$f\" ] || continue; b=\"$(basename \"$f\")\"; [ \"$b\" = \".\" ] || [ \"$b\" = \"..\" ] && continue; if [ -d \"$f\" ]; then t=d; else t=f; fi; printf '%s\\t%s\\t%s\\n' \"$t\" \"$b\" \"$f\"; done".into(),
                        "_".into(),
                        path,
                    ],
                    &empty_env,
                )
                .await?;
                let mut entries = Vec::new();
                for line in res.stdout.lines() {
                    let mut parts = line.split('\t');
                    let kind = parts.next().unwrap_or("");
                    let name = parts.next().unwrap_or("").to_string();
                    let full_path = parts.next().unwrap_or("").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    entries.push(SandboxFsEntry {
                        name,
                        path: full_path,
                        is_dir: kind == "d",
                        size_bytes: 0,
                        modified_ms: 0,
                    });
                }
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    entries,
                    ..Default::default()
                })
            }
        }
    }
}
