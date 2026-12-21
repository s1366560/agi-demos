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
use serde_json::json;

pub use crate::cubesandbox_config::CubeSandboxConfig;
use crate::cubesandbox_config::{
    build_shell_command, validate_cube_config, CubeCreateResponse, CubeSandboxInfo,
};
use crate::cubesandbox_http::{
    classify_cube_http_error, cube_exec_connect_timeout, map_net_guard_err, prepare_cube_request,
    prepare_cube_streaming_request, read_bounded_err_text, send_envd_kill_signal,
    stream_and_parse_envd_process, EnvdStreamOutcome, DEFAULT_CUBE_MAX_OUTPUT_BYTES,
    MAX_CUBE_JSON_BYTES,
};
use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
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

    fn api_url(&self, cfg: &CubeSandboxConfig, path: &str) -> String {
        format!(
            "{}/{}",
            cfg.api_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    fn control_headers(&self, cfg: &CubeSandboxConfig) -> SandboxProviderResult<HeaderMap> {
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
        let cfg = self.config();
        let template_id = spec
            .template_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.default_template_id.clone());
        let timeout = spec.timeout_secs.unwrap_or(cfg.default_timeout_secs);
        let mut metadata = spec.metadata.clone();
        metadata.insert("agistack_tenant".into(), spec.tenant_id.clone());
        metadata.insert("agistack_session".into(), spec.session_id.clone());

        let payload = json!({
            "templateID": template_id,
            "timeout": timeout,
            "metadata": metadata,
            "envVars": spec.env_vars,
            "allowInternetAccess": spec.allow_internet_access || cfg.allow_internet_access,
        });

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
            .json(&payload)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_bounded_err_text(resp).await;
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

        let now = now_ms();
        let instance = SandboxInstance {
            sandbox_id: created.sandbox_id.clone(),
            provider_id: self.provider_id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: created.template_id.unwrap_or(template_id),
            state: SandboxState::Running,
            workdir: spec.workdir.unwrap_or_else(|| cfg.default_workdir.clone()),
            access_token: created.envd_access_token,
            endpoint: Some(envd_base),
            created_at_ms: now,
            last_used_at_ms: now,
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
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(SandboxProviderError::Transport(format!(
                "GET /sandboxes/{sandbox_id} returned {}",
                resp.status()
            )));
        }
        let info: CubeSandboxInfo = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        let state = match info.state.as_deref() {
            Some("paused") => SandboxState::Paused,
            Some("stopped") => SandboxState::Stopped,
            _ => SandboxState::Running,
        };
        let (envd_base, _) = self.envd_route(&cfg, &info.sandbox_id, None);
        let now = now_ms();
        Ok(Some(SandboxInstance {
            sandbox_id: info.sandbox_id,
            provider_id: self.provider_id.clone(),
            tenant_id: info
                .metadata
                .get("agistack_tenant")
                .cloned()
                .unwrap_or_else(|| "default".into()),
            session_id: info
                .metadata
                .get("agistack_session")
                .cloned()
                .unwrap_or_default(),
            template_id: info
                .template_id
                .unwrap_or_else(|| cfg.default_template_id.clone()),
            state,
            workdir: cfg.default_workdir.clone(),
            access_token: None,
            endpoint: Some(envd_base),
            created_at_ms: now,
            last_used_at_ms: now,
        }))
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

    async fn exec(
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

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        self.envd_fs_op(sandbox_id, req).await
    }
}

#[path = "cubesandbox_fs.rs"]
mod fs;

#[cfg(test)]
#[path = "cubesandbox_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cubesandbox_remediation_tests.rs"]
mod remediation_tests;
