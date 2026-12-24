//! Hardened Docker [`CloudSandboxProvider`] wrapping `agistack-sandbox-docker`.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::ports_container::{ContainerRuntime, ContainerSpec, NamedVolumeMount};
use agistack_runtime::{
    SandboxExecRequest, SandboxExecResult, SandboxFsEntry, SandboxFsOp, SandboxFsRequest,
    SandboxFsResult,
};
use agistack_sandbox_docker::{
    DockerContainerRuntime, DockerExecSpec, DockerHardeningPolicy, DEFAULT_EPHEMERAL_MEMORY_BYTES,
    DEFAULT_EPHEMERAL_NANO_CPUS, DEFAULT_MAX_ARCHIVE_FILE_BYTES,
};
use async_trait::async_trait;
use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
};

const INTERNAL_FS_TIMEOUT_MS: u64 = 15_000;
const INTERNAL_FS_MAX_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockerCloudSandboxConfig {
    pub image: String,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_workdir")]
    pub workdir: String,
    #[serde(default)]
    pub hardening: DockerHardeningPolicy,
    #[serde(default = "default_memory_bytes")]
    pub memory_bytes: i64,
    #[serde(default = "default_nano_cpus")]
    pub nano_cpus: i64,
    #[serde(default = "default_readonly_rootfs")]
    pub readonly_rootfs: bool,
}

fn default_workdir() -> String {
    "/workspace".into()
}

fn default_memory_bytes() -> i64 {
    DEFAULT_EPHEMERAL_MEMORY_BYTES
}

fn default_nano_cpus() -> i64 {
    DEFAULT_EPHEMERAL_NANO_CPUS
}

fn default_readonly_rootfs() -> bool {
    true
}

impl Default for DockerCloudSandboxConfig {
    fn default() -> Self {
        Self {
            image: "agistack/execd:latest".into(),
            allow_network: false,
            workdir: default_workdir(),
            hardening: DockerHardeningPolicy::default(),
            memory_bytes: default_memory_bytes(),
            nano_cpus: default_nano_cpus(),
            readonly_rootfs: default_readonly_rootfs(),
        }
    }
}

fn validate_workdir(raw: &str) -> SandboxProviderResult<String> {
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(SandboxProviderError::InvalidConfig(
            "docker sandbox workdir contains invalid control characters".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') {
        return Err(SandboxProviderError::InvalidConfig(
            "docker sandbox workdir must be a non-empty absolute path".into(),
        ));
    }
    if trimmed.split('/').any(|seg| seg == "..") {
        return Err(SandboxProviderError::InvalidConfig(
            "docker sandbox workdir must not contain '..' traversal segments".into(),
        ));
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        Ok("/".into())
    } else {
        Ok(normalized.to_string())
    }
}

struct ManagedVolumeRecord {
    name: String,
    labels: Vec<(String, String)>,
}

/// Hardened per-session Docker container sandbox provider.
pub struct DockerCloudSandboxProvider {
    config: RwLock<DockerCloudSandboxConfig>,
    socket_override: Option<String>,
    instances: Arc<RwLock<BTreeMap<String, SandboxInstance>>>,
    volumes: Arc<RwLock<BTreeMap<String, ManagedVolumeRecord>>>,
}

impl DockerCloudSandboxProvider {
    pub fn new(config: DockerCloudSandboxConfig) -> Self {
        Self {
            config: RwLock::new(config),
            socket_override: None,
            instances: Arc::new(RwLock::new(BTreeMap::new())),
            volumes: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn with_socket_path(mut self, path: impl Into<String>) -> Self {
        self.socket_override = Some(path.into());
        self
    }

    pub fn config(&self) -> DockerCloudSandboxConfig {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn validate_config(config: &DockerCloudSandboxConfig) -> SandboxProviderResult<()> {
        config
            .hardening
            .validate()
            .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))?;
        validate_workdir(&config.workdir)?;
        Ok(())
    }

    /// Update configuration in-place while preserving live `instances` and `volumes` maps.
    pub fn reconfigure(&self, next: DockerCloudSandboxConfig) -> SandboxProviderResult<()> {
        Self::validate_config(&next)?;
        let mut guard = self
            .config
            .write()
            .map_err(|_| SandboxProviderError::Execution("docker config lock poisoned".into()))?;
        *guard = next;
        Ok(())
    }

    /// Build a hardened [`ContainerSpec`] (and optional private writable workspace volume when
    /// `readonly_rootfs == true`) strictly passing `workdir` as positional `$1`.
    pub fn build_container_spec(
        &self,
        spec: &SandboxCreateSpec,
        sandbox_suffix: &str,
    ) -> SandboxProviderResult<(ContainerSpec, Option<NamedVolumeMount>)> {
        let cfg = self.config();
        let image = spec
            .template_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| cfg.image.clone());
        let workdir = validate_workdir(spec.workdir.as_deref().unwrap_or(cfg.workdir.as_str()))?;
        let sandbox_name = format!("agistack-sbx-{sandbox_suffix}");
        let labels = vec![
            ("agistack.managed".into(), "true".into()),
            ("agistack.tenant_id".into(), spec.tenant_id.clone()),
            ("agistack.session_id".into(), spec.session_id.clone()),
            ("agistack.sandbox_name".into(), sandbox_name.clone()),
        ];

        let network_mode = if spec.allow_internet_access || cfg.allow_network {
            "bridge"
        } else {
            "none"
        };

        let volume = if cfg.readonly_rootfs && workdir != "/" {
            Some(NamedVolumeMount {
                name: format!("agistack-sbx-ws-{sandbox_suffix}"),
                container_path: workdir.clone(),
                read_only: false,
                labels: vec![
                    ("agistack.managed".into(), "true".into()),
                    ("agistack.sandbox_name".into(), sandbox_name),
                ],
            })
        } else {
            None
        };

        let container_spec = ContainerSpec {
            image,
            cmd: Some(vec![
                "sh".into(),
                "-c".into(),
                "mkdir -p -- \"$1\" && exec sleep infinity".into(),
                "_".into(),
                workdir,
            ]),
            env: spec
                .env_vars
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            labels,
            ports: Vec::new(),
            shm_size_bytes: None,
            seccomp_profile: None,
            named_volumes: volume.iter().cloned().collect(),
            network_mode: Some(network_mode.into()),
            memory_bytes: Some(cfg.memory_bytes),
            nano_cpus: Some(cfg.nano_cpus),
            readonly_rootfs: cfg.readonly_rootfs,
        };
        Ok((container_spec, volume))
    }

    async fn connect_runtime(&self) -> SandboxProviderResult<DockerContainerRuntime> {
        let cfg = self.config();
        let connected = {
            #[cfg(unix)]
            if let Some(sock) = self.socket_override.as_deref() {
                DockerContainerRuntime::connect_unix(sock).await
            } else {
                DockerContainerRuntime::connect().await
            }
            #[cfg(not(unix))]
            {
                DockerContainerRuntime::connect().await
            }
        };
        connected
            .map(|rt| rt.with_hardening(cfg.hardening))
            .map_err(|e| {
                SandboxProviderError::Unavailable(
                    "docker".into(),
                    format!("docker daemon error: {e}"),
                )
            })
    }

    /// Execute a command inside a running sandbox container via `bollard` with
    /// explicit wall-clock timeout, bounded stdout/stderr, and optional cancellation.
    pub async fn exec_with_cancel(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
        cancel: Option<CancellationToken>,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let cfg = self.config();
        let runtime = self.connect_runtime().await?;
        let cwd = req
            .cwd
            .as_deref()
            .map(|c| Self::normalize_path_with(&cfg.workdir, c))
            .unwrap_or_else(|| cfg.workdir.clone());
        let mut cmd = Vec::with_capacity(req.args.len() + 1);
        cmd.push(req.command);
        cmd.extend(req.args);
        let timeout_ms = req.timeout_ms.unwrap_or(30_000).clamp(500, 300_000);
        let max_output_bytes = req
            .max_output_bytes
            .unwrap_or(256 * 1024)
            .clamp(1024, 4 * 1024 * 1024);

        let out = runtime
            .exec_in_container(
                sandbox_id,
                &DockerExecSpec {
                    cmd,
                    env: req.extra_env.into_iter().collect(),
                    working_dir: Some(cwd),
                    timeout_ms,
                    max_output_bytes,
                    cancel,
                },
            )
            .await
            .map_err(|e| SandboxProviderError::Execution(format!("docker exec failed: {e}")))?;

        Ok(SandboxExecResult {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
            stdout_truncated: out.stdout_truncated,
            stderr_truncated: out.stderr_truncated,
            cancelled: out.cancelled,
            duration_ms: out.duration_ms,
            backend: Some("docker".into()),
            denial: None,
        })
    }

    async fn run_internal_sh(
        &self,
        runtime: &DockerContainerRuntime,
        sandbox_id: &str,
        workdir: &str,
        script: &str,
        arg1: &str,
    ) -> SandboxProviderResult<agistack_sandbox_docker::DockerExecOutput> {
        runtime
            .exec_in_container(
                sandbox_id,
                &DockerExecSpec {
                    cmd: vec![
                        "sh".into(),
                        "-c".into(),
                        script.into(),
                        "_".into(),
                        arg1.into(),
                    ],
                    env: Vec::new(),
                    working_dir: Some(workdir.to_string()),
                    timeout_ms: INTERNAL_FS_TIMEOUT_MS,
                    max_output_bytes: INTERNAL_FS_MAX_OUTPUT_BYTES,
                    cancel: None,
                },
            )
            .await
            .map_err(|e| SandboxProviderError::Execution(format!("docker exec failed: {e}")))
    }

    fn normalize_path_with(default_workdir: &str, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." {
            return default_workdir.to_string();
        }
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!(
                "{}/{}",
                default_workdir.trim_end_matches('/'),
                trimmed.trim_start_matches("./")
            )
        }
    }

    fn split_archive_target_with(default_workdir: &str, abs_path: &str) -> (String, String) {
        let workdir = default_workdir.trim_end_matches('/');
        if !workdir.is_empty() {
            let prefix = format!("{workdir}/");
            if let Some(rel) = abs_path.strip_prefix(&prefix) {
                return (workdir.to_string(), rel.to_string());
            }
        }
        (
            "/".to_string(),
            abs_path.trim_start_matches('/').to_string(),
        )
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
            supports_egress_policy: true,
            supports_persistent_session: true,
            supports_volumes: false,
            supports_volume_v2_private_data: false,
            supports_volume_hot_attach: false,
            supports_volume_content_read: false,
            supports_durable_workspace: false,
        }
    }

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        let cfg = self.config();
        let started = now_ms();
        let res = self.connect_runtime().await;
        let latency_ms = now_ms().saturating_sub(started);
        match res {
            Ok(_) => Ok(ProviderHealth {
                provider_id: "docker".into(),
                healthy: true,
                latency_ms,
                message: format!("Docker daemon reachable (image: {})", cfg.image),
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
        if spec.require_durable_volume {
            return Err(SandboxProviderError::DurabilityViolation(
                "docker/DinD provider is ephemeral_local_dev and does not support durable cross-node workspaces".into(),
            ));
        }
        if !spec.volume_mounts.is_empty() {
            return Err(SandboxProviderError::Unsupported(
                "docker".into(),
                "external persistent volume mounts are not supported by docker/DinD provider"
                    .into(),
            ));
        }
        let cfg = self.config();
        let runtime = self.connect_runtime().await?;
        let suffix = Uuid::new_v4().simple().to_string()[..12].to_string();
        let (container_spec, volume) = self.build_container_spec(&spec, &suffix)?;
        let image = container_spec.image.clone();
        let workdir = validate_workdir(spec.workdir.as_deref().unwrap_or(cfg.workdir.as_str()))?;

        let container_id = match runtime.create(&container_spec).await {
            Ok(id) => id,
            Err(err) => {
                if let Some(vol) = &volume {
                    let _ = runtime.remove_volume(&vol.name, &vol.labels).await;
                }
                return Err(SandboxProviderError::Execution(err.to_string()));
            }
        };

        if let Err(err) = runtime.start(&container_id).await {
            let _ = runtime.remove(&container_id).await;
            if let Some(vol) = &volume {
                let _ = runtime.remove_volume(&vol.name, &vol.labels).await;
            }
            return Err(SandboxProviderError::Execution(err.to_string()));
        }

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
            volume_mounts: Vec::new(),
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: spec.metadata,
        };
        if let Ok(mut guard) = self.instances.write() {
            guard.insert(container_id.clone(), instance.clone());
        }
        if let Some(vol) = volume {
            if let Ok(mut guard) = self.volumes.write() {
                guard.insert(
                    container_id,
                    ManagedVolumeRecord {
                        name: vol.name,
                        labels: vol.labels,
                    },
                );
            }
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
        let tracked_volume = self
            .volumes
            .write()
            .ok()
            .and_then(|mut g| g.remove(sandbox_id));
        let fallback_volumes = if tracked_volume.is_none() {
            runtime
                .inspect_managed_workspace_volumes(sandbox_id)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let _ = runtime.stop(sandbox_id).await;
        let _ = runtime.remove(sandbox_id).await;
        if let Some(vol) = tracked_volume {
            let _ = runtime.remove_volume(&vol.name, &vol.labels).await;
        } else {
            for (vol_name, req_labels) in fallback_volumes {
                let _ = runtime.remove_volume(&vol_name, &req_labels).await;
            }
        }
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
        self.exec_with_cancel(sandbox_id, req, None).await
    }

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let cfg = self.config();
        let runtime = self.connect_runtime().await?;
        let path = Self::normalize_path_with(&cfg.workdir, &req.path);
        match req.op {
            SandboxFsOp::Exists | SandboxFsOp::Stat => {
                let res = self
                    .run_internal_sh(
                        &runtime,
                        sandbox_id,
                        &cfg.workdir,
                        "if [ -d \"$1\" ]; then echo dir; elif [ -f \"$1\" ]; then echo file; stat -c '%s %Y' \"$1\" 2>/dev/null || echo '0 0'; else echo missing; fi",
                        &path,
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
                let maybe_bytes = runtime
                    .download_file_from_container(sandbox_id, &path, DEFAULT_MAX_ARCHIVE_FILE_BYTES)
                    .await
                    .map_err(|e| {
                        SandboxProviderError::Execution(format!("docker read_file failed: {e}"))
                    })?;
                let Some(bytes) = maybe_bytes else {
                    return Ok(SandboxFsResult {
                        ok: false,
                        exists: false,
                        error: Some(format!("file not found: {path}")),
                        ..Default::default()
                    });
                };
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    content_base64: Some(encoded),
                    ..Default::default()
                })
            }
            SandboxFsOp::WriteFile => {
                let b64 = req.content_base64.unwrap_or_default();
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| {
                        SandboxProviderError::Execution(format!("invalid base64 payload: {e}"))
                    })?;
                let (base_dir, rel_path) = Self::split_archive_target_with(&cfg.workdir, &path);
                runtime
                    .upload_file_to_container(sandbox_id, &base_dir, &rel_path, &bytes)
                    .await
                    .map_err(|e| {
                        SandboxProviderError::Execution(format!("docker write_file failed: {e}"))
                    })?;
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    ..Default::default()
                })
            }
            SandboxFsOp::Mkdir => {
                let script = if req.recursive {
                    "mkdir -p -- \"$1\""
                } else {
                    "mkdir -- \"$1\""
                };
                let res = self
                    .run_internal_sh(&runtime, sandbox_id, &cfg.workdir, script, &path)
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
                let script = if req.recursive {
                    "rm -rf -- \"$1\""
                } else {
                    "rm -f -- \"$1\""
                };
                let res = self
                    .run_internal_sh(&runtime, sandbox_id, &cfg.workdir, script, &path)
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
                let res = self
                    .run_internal_sh(
                        &runtime,
                        sandbox_id,
                        &cfg.workdir,
                        "for f in \"$1\"/* \"$1\"/.*; do [ -e \"$f\" ] || continue; b=\"$(basename \"$f\")\"; [ \"$b\" = \".\" ] || [ \"$b\" = \"..\" ] && continue; if [ -d \"$f\" ]; then t=d; else t=f; fi; printf '%s\\t%s\\t%s\\n' \"$t\" \"$b\" \"$f\"; done",
                        &path,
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

#[cfg(test)]
#[path = "docker_provider_tests.rs"]
mod tests;
