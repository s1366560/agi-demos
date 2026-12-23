//! TencentCloud/CubeSandbox (and E2B-compatible) MicroVM [`CloudSandboxProvider`].
//!
//! Control plane: CubeAPI / E2B REST (`/sandboxes`, `/sandboxes/{id}`, `/pause`, `/resume`, `/timeout`).
//! Data plane: `envd` daemon on port `49983` routed via `49983-{sandbox_id}.{domain}`
//! (or `proxy_node_ip:proxy_port` with `Host: 49983-{sandbox_id}.{domain}` when wildcard DNS is unavailable).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_net_guard::read_response_json_strict;
use agistack_runtime::{SandboxExecRequest, SandboxExecResult, SandboxFsRequest, SandboxFsResult};
use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, HOST};
use reqwest::StatusCode;
use serde_json::{json, Map, Value};

pub use crate::cubesandbox_config::CubeSandboxConfig;
use crate::cubesandbox_config::{
    cube_info_to_instance, validate_cube_config, CubeCreateResponse, CubeSandboxInfo,
    CubeVolumeMountDto,
};
use crate::cubesandbox_http::{
    classify_cube_http_error, map_net_guard_err, prepare_cube_request, read_bounded_err_text,
    MAX_CUBE_JSON_BYTES,
};
use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
};
use crate::provider_workspace::{
    ensure_durable_workdir_mount, validate_volume_mounts, VmSnapshotCreateSpec, VmSnapshotInfo,
    VolumeAttachSpec, VolumeContentUrl, VolumeContentUrlSpec, VolumeCreateSpec, VolumeInfo,
    VolumeMountSpec,
};

const CONTROL_PLANE_TIMEOUT: Duration = Duration::from_secs(30);

/// CubeSandbox / E2B-compatible hardware-isolated MicroVM provider.
pub struct CubeSandboxProvider {
    provider_id: String,
    display_name: String,
    config: RwLock<CubeSandboxConfig>,
    instances: Arc<RwLock<BTreeMap<String, SandboxInstance>>>,
}

impl CubeSandboxProvider {
    pub fn new(config: CubeSandboxConfig) -> SandboxProviderResult<Self> {
        Self::with_identity("cubesandbox", "CubeSandbox (MicroVM / E2B)", config)
    }

    pub fn validate_config(config: &CubeSandboxConfig) -> SandboxProviderResult<()> {
        validate_cube_config(config)
    }

    pub fn with_identity(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        config: CubeSandboxConfig,
    ) -> SandboxProviderResult<Self> {
        Self::validate_config(&config)?;
        Ok(Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            config: RwLock::new(config),
            instances: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    pub fn config(&self) -> CubeSandboxConfig {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Atomically update configuration in-place while preserving live cached `instances`
    /// (and their `envdAccessToken`s) whenever the normalized control-plane `api_url`
    /// stays on the same endpoint. Clears `instances` only if `api_url` points to a
    /// different cluster so tokens are never sent to another cluster.
    pub fn reconfigure(&self, next: CubeSandboxConfig) -> SandboxProviderResult<()> {
        Self::validate_config(&next)?;
        let endpoint_changed = {
            let mut guard = self.config.write().map_err(|_| {
                SandboxProviderError::Execution("cubesandbox config lock poisoned".into())
            })?;
            let old_url = guard.api_url.trim().trim_end_matches('/');
            let new_url = next.api_url.trim().trim_end_matches('/');
            let changed = old_url != new_url;
            *guard = next;
            changed
        };
        if endpoint_changed {
            if let Ok(mut instances) = self.instances.write() {
                instances.clear();
            }
        }
        Ok(())
    }

    pub(super) fn api_url(&self, cfg: &CubeSandboxConfig, path: &str) -> String {
        format!(
            "{}/{}",
            cfg.api_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    pub(super) fn control_headers(
        &self,
        cfg: &CubeSandboxConfig,
    ) -> SandboxProviderResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(key) = cfg
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bearer = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))?;
            let api_key = HeaderValue::from_str(key)
                .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))?;
            headers.insert(AUTHORIZATION, bearer);
            headers.insert(HeaderName::from_static("x-api-key"), api_key);
        }
        Ok(headers)
    }

    fn envd_route(
        &self,
        cfg: &CubeSandboxConfig,
        sandbox_id: &str,
        domain_override: Option<&str>,
    ) -> (String, String) {
        let domain = domain_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(cfg.domain.as_str());
        let virtual_host = format!("49983-{sandbox_id}.{domain}");
        let scheme = cfg
            .proxy_scheme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if cfg.proxy_port == 443 {
                "https"
            } else {
                "http"
            });
        if let Some(proxy_ip) = cfg
            .proxy_node_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let host_part = if proxy_ip.contains(':') && !proxy_ip.starts_with('[') {
                format!("[{proxy_ip}]")
            } else {
                proxy_ip.to_string()
            };
            let base = format!("{scheme}://{host_part}:{}", cfg.proxy_port);
            (base, virtual_host)
        } else {
            let base = format!("{scheme}://{virtual_host}");
            (base, virtual_host)
        }
    }

    fn envd_headers(
        &self,
        cfg: &CubeSandboxConfig,
        virtual_host: &str,
        access_token: Option<&str>,
    ) -> SandboxProviderResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        if cfg
            .proxy_node_ip
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let host_val = HeaderValue::from_str(virtual_host)
                .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))?;
            headers.insert(HOST, host_val);
        }
        if let Some(token) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
            let val = HeaderValue::from_str(token)
                .map_err(|e| SandboxProviderError::InvalidConfig(e.to_string()))?;
            headers.insert(HeaderName::from_static("x-access-token"), val);
        }
        Ok(headers)
    }

    fn cached_instance(&self, sandbox_id: &str) -> Option<SandboxInstance> {
        self.instances
            .read()
            .ok()
            .and_then(|g| g.get(sandbox_id).cloned())
    }

    async fn wait_envd_ready(
        &self,
        base_url: &str,
        headers: &HeaderMap,
    ) -> SandboxProviderResult<()> {
        let health_url = format!("{}/health", base_url.trim_end_matches('/'));
        for _ in 0..20 {
            let (client, url) =
                prepare_cube_request(&health_url, Duration::from_secs(2), MAX_CUBE_JSON_BYTES)
                    .await?;
            if let Ok(resp) = client.get(url).headers(headers.clone()).send().await {
                if resp.status().as_u16() == 204 || resp.status().is_success() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(SandboxProviderError::Unavailable(
            self.provider_id.clone(),
            "envd /health probe timed out".into(),
        ))
    }

    pub(super) async fn fetch_remote_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}")),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("GET /sandboxes/{sandbox_id} failed"),
                status,
                Some(&body),
            ));
        }
        let info: CubeSandboxInfo = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        let (envd_base, _) = self.envd_route(&cfg, &info.sandbox_id, None);
        Ok(Some(cube_info_to_instance(
            &self.provider_id,
            &cfg,
            envd_base,
            info,
        )))
    }

    fn normalize_sandbox_path(&self, cfg: &CubeSandboxConfig, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." {
            return cfg.default_workdir.clone();
        }
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!(
                "{}/{}",
                cfg.default_workdir.trim_end_matches('/'),
                trimmed.trim_start_matches("./")
            )
        }
    }
}

#[async_trait]
impl CloudSandboxProvider for CubeSandboxProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn capabilities(&self) -> SandboxProviderCapabilities {
        SandboxProviderCapabilities {
            hardware_isolated: true,
            supports_pause_resume: true,
            supports_snapshots: true,
            supports_remote_fs: true,
            supports_egress_policy: true,
            supports_persistent_session: true,
            supports_volumes: true,
            supports_volume_v2_private_data: true,
            supports_volume_hot_attach: true,
            supports_volume_content_read: false,
            supports_durable_workspace: true,
        }
    }

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        let cfg = self.config();
        let started = now_ms();
        let headers = self.control_headers(&cfg)?;
        let url = self.api_url(&cfg, "/sandboxes");
        let resp = match prepare_cube_request(&url, Duration::from_secs(5), MAX_CUBE_JSON_BYTES)
            .await
        {
            Ok((client, validated_url)) => client.get(validated_url).headers(headers).send().await,
            Err(e) => {
                return Ok(ProviderHealth {
                    provider_id: self.provider_id.clone(),
                    healthy: false,
                    latency_ms: now_ms().saturating_sub(started),
                    message: format!("CubeAPI blocked or unreachable: {e}"),
                });
            }
        };
        let latency_ms = now_ms().saturating_sub(started);
        match resp {
            Ok(r) if r.status().is_success() => Ok(ProviderHealth {
                provider_id: self.provider_id.clone(),
                healthy: true,
                latency_ms,
                message: format!("CubeAPI reachable at {}", cfg.api_url),
            }),
            Ok(r) => Ok(ProviderHealth {
                provider_id: self.provider_id.clone(),
                healthy: false,
                latency_ms,
                message: format!("CubeAPI returned HTTP {}", r.status().as_u16()),
            }),
            Err(e) => Ok(ProviderHealth {
                provider_id: self.provider_id.clone(),
                healthy: false,
                latency_ms,
                message: format!("CubeAPI unreachable: {e}"),
            }),
        }
    }

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        let validated_mounts = validate_volume_mounts(&spec.volume_mounts)?;
        let cfg = self.config();
        let workdir = spec.workdir.unwrap_or_else(|| cfg.default_workdir.clone());
        if spec.require_durable_volume {
            ensure_durable_workdir_mount(&validated_mounts, &workdir)?;
        }
        let template_id = spec
            .template_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.default_template_id.clone());
        let timeout = spec.timeout_secs.unwrap_or(cfg.default_timeout_secs);
        let mut metadata = spec.metadata.clone();
        metadata.insert("agistack_tenant".into(), spec.tenant_id.clone());
        metadata.insert("agistack_session".into(), spec.session_id.clone());

        let mut payload = Map::new();
        payload.insert("templateID".into(), json!(template_id));
        payload.insert("timeout".into(), json!(timeout));
        payload.insert("metadata".into(), json!(metadata));
        payload.insert("envVars".into(), json!(spec.env_vars));
        payload.insert(
            "allowInternetAccess".into(),
            json!(spec.allow_internet_access || cfg.allow_internet_access),
        );
        if !validated_mounts.is_empty() {
            let wire_mounts: Vec<CubeVolumeMountDto> = validated_mounts
                .iter()
                .map(|m| CubeVolumeMountDto {
                    name: m.volume_id.clone(),
                    path: m.mount_path.clone(),
                    read_only: m.read_only,
                })
                .collect();
            payload.insert("volumeMounts".into(), json!(wire_mounts));
        }

        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, "/sandboxes"),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_bounded_err_text(resp).await;
            if status == StatusCode::CONFLICT {
                return Err(SandboxProviderError::Conflict(format!(
                    "POST /sandboxes conflict ({status}): {text}"
                )));
            }
            return Err(SandboxProviderError::Unavailable(
                self.provider_id.clone(),
                format!("POST /sandboxes failed ({status}): {text}"),
            ));
        }

        let created: CubeCreateResponse = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;

        let (envd_base, virtual_host) =
            self.envd_route(&cfg, &created.sandbox_id, created.domain.as_deref());
        let envd_headers =
            self.envd_headers(&cfg, &virtual_host, created.envd_access_token.as_deref())?;
        self.wait_envd_ready(&envd_base, &envd_headers).await?;

        let response_mounts = if created.volume_mounts.is_empty() {
            validated_mounts
        } else {
            created
                .volume_mounts
                .into_iter()
                .map(VolumeMountSpec::from)
                .collect()
        };
        let merged_meta = if created.metadata.is_empty() {
            metadata
        } else {
            created.metadata
        };
        let now = now_ms();
        let instance = SandboxInstance {
            sandbox_id: created.sandbox_id.clone(),
            provider_id: self.provider_id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: created.template_id.unwrap_or(template_id),
            state: SandboxState::Running,
            workdir,
            access_token: created.envd_access_token,
            endpoint: Some(envd_base),
            created_at_ms: now,
            last_used_at_ms: now,
            volume_mounts: response_mounts,
            backend: created.backend,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: merged_meta,
        };
        if let Ok(mut guard) = self.instances.write() {
            guard.insert(created.sandbox_id, instance.clone());
        }
        Ok(instance)
    }

    async fn get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        if let Some(cached) = self.cached_instance(sandbox_id) {
            return Ok(Some(cached));
        }
        self.fetch_remote_sandbox(sandbox_id).await
    }

    async fn pause_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/pause")),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("pause sandbox '{sandbox_id}' failed"),
                status,
                Some(&err_body),
            ));
        }
        if let Ok(mut guard) = self.instances.write() {
            if let Some(inst) = guard.get_mut(sandbox_id) {
                inst.state = SandboxState::Paused;
            }
        }
        Ok(())
    }

    async fn resume_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<SandboxInstance> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/resume")),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&json!({ "timeout": cfg.default_timeout_secs }))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("resume sandbox '{sandbox_id}' failed"),
                status,
                Some(&err_body),
            ));
        }
        let mut inst = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        inst.state = SandboxState::Running;
        inst.last_used_at_ms = now_ms();
        if let Ok(mut guard) = self.instances.write() {
            guard.insert(sandbox_id.to_string(), inst.clone());
        }
        Ok(inst)
    }

    async fn destroy_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}")),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .delete(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            let status = resp.status();
            let err_body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("delete sandbox '{sandbox_id}' failed"),
                status,
                Some(&err_body),
            ));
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

    async fn list_remote_sandboxes(&self) -> SandboxProviderResult<Vec<SandboxInstance>> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        // Strictly Cube-native `GET /sandboxes` (includes running, paused, and `unknown`).
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, "/sandboxes"),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            return Err(classify_cube_http_error(
                &self.provider_id,
                "GET /sandboxes failed",
                status,
                Some(&body),
            ));
        }
        let infos: Vec<CubeSandboxInfo> = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        Ok(infos
            .into_iter()
            .map(|info| {
                let (envd_base, _) = self.envd_route(&cfg, &info.sandbox_id, None);
                cube_info_to_instance(&self.provider_id, &cfg, envd_base, info)
            })
            .collect())
    }

    fn register_external_instance(
        &self,
        mut instance: SandboxInstance,
    ) -> SandboxProviderResult<()> {
        if instance.sandbox_id.trim().is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "external sandbox_id must not be empty".into(),
            ));
        }
        if instance.provider_id != self.provider_id {
            return Err(SandboxProviderError::InvalidConfig(format!(
                "external instance provider '{}' does not match '{}'",
                instance.provider_id, self.provider_id
            )));
        }
        if instance.endpoint.is_none() {
            let cfg = self.config();
            let (envd_base, _) = self.envd_route(&cfg, &instance.sandbox_id, None);
            instance.endpoint = Some(envd_base);
        }
        let mut guard = self
            .instances
            .write()
            .map_err(|_| SandboxProviderError::Execution("instances lock poisoned".into()))?;
        guard.insert(instance.sandbox_id.clone(), instance);
        Ok(())
    }

    async fn create_volume(&self, spec: VolumeCreateSpec) -> SandboxProviderResult<VolumeInfo> {
        self.cube_create_volume(spec).await
    }

    async fn get_volume(&self, volume_id: &str) -> SandboxProviderResult<Option<VolumeInfo>> {
        self.cube_get_volume(volume_id).await
    }

    async fn list_volumes(&self) -> SandboxProviderResult<Vec<VolumeInfo>> {
        self.cube_list_volumes().await
    }

    async fn delete_volume(&self, volume_id: &str) -> SandboxProviderResult<()> {
        self.cube_delete_volume(volume_id).await
    }

    async fn attach_volume(
        &self,
        sandbox_id: &str,
        spec: VolumeAttachSpec,
    ) -> SandboxProviderResult<()> {
        self.cube_attach_volume(sandbox_id, spec).await
    }

    async fn get_volume_content_url(
        &self,
        volume_id: &str,
        spec: VolumeContentUrlSpec,
    ) -> SandboxProviderResult<VolumeContentUrl> {
        self.cube_get_volume_content_url(volume_id, spec).await
    }

    async fn create_vm_snapshot(
        &self,
        sandbox_id: &str,
        spec: VmSnapshotCreateSpec,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        self.cube_create_vm_snapshot(sandbox_id, spec).await
    }

    async fn get_vm_snapshot(
        &self,
        snapshot_id_or_name: &str,
    ) -> SandboxProviderResult<Option<VmSnapshotInfo>> {
        self.cube_get_vm_snapshot(snapshot_id_or_name).await
    }

    async fn list_vm_snapshots(
        &self,
        sandbox_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<VmSnapshotInfo>> {
        self.cube_list_vm_snapshots(sandbox_id, None).await
    }

    async fn delete_vm_snapshot(&self, snapshot_id: &str) -> SandboxProviderResult<()> {
        self.cube_delete_vm_snapshot(snapshot_id).await
    }

    async fn rollback_vm_snapshot(
        &self,
        sandbox_id: &str,
        snapshot_id: &str,
    ) -> SandboxProviderResult<()> {
        self.cube_rollback_vm_snapshot(sandbox_id, snapshot_id)
            .await
    }

    async fn wait_vm_snapshot_remote_ready(
        &self,
        snapshot_id_or_name: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        self.cube_wait_vm_snapshot_remote_ready(snapshot_id_or_name, timeout, poll_interval)
            .await
    }

    async fn wait_pause_remote_ready(
        &self,
        sandbox_id: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> SandboxProviderResult<SandboxInstance> {
        self.cube_wait_pause_remote_ready(sandbox_id, timeout, poll_interval)
            .await
    }

    async fn exec(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        self.envd_exec(sandbox_id, req).await
    }

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        self.envd_fs_op(sandbox_id, req).await
    }
}

#[path = "cubesandbox_exec.rs"]
mod exec;

#[path = "cubesandbox_fs.rs"]
mod fs;

#[path = "cubesandbox_volumes.rs"]
mod volumes;

#[path = "cubesandbox_snapshots.rs"]
mod snapshots;

#[cfg(test)]
#[path = "cubesandbox_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cubesandbox_remediation_tests.rs"]
mod remediation_tests;
