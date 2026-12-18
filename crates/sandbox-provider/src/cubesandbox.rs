//! TencentCloud/CubeSandbox (and E2B-compatible) MicroVM [`CloudSandboxProvider`].
//!
//! Control plane: CubeAPI / E2B REST (`/sandboxes`, `/sandboxes/{id}`, `/pause`, `/resume`, `/timeout`).
//! Data plane: `envd` daemon on port `49983` routed via `49983-{sandbox_id}.{domain}`
//! (or `proxy_node_ip:proxy_port` with `Host: 49983-{sandbox_id}.{domain}` when wildcard DNS is unavailable).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult, SandboxFsRequest, SandboxFsResult};
use async_trait::async_trait;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, HOST};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
};

/// Configuration for [`CubeSandboxProvider`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CubeSandboxConfig {
    /// Control-plane base URL (e.g. `http://127.0.0.1:3000` for CubeSandbox or `https://api.e2b.app`).
    pub api_url: String,
    /// Optional API key sent as both `Authorization: Bearer` and `X-API-Key`.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Sandbox virtual host domain (default: `cube.app` for CubeSandbox, `e2b.app` for E2B).
    #[serde(default = "default_domain")]
    pub domain: String,
    /// Optional CubeProxy node IP/host when wildcard DNS for `49983-{id}.{domain}` is unavailable.
    #[serde(default)]
    pub proxy_node_ip: Option<String>,
    /// Optional CubeProxy port (default: 80 for http, 443 for https).
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    /// Optional explicit scheme for `envd` data plane (`http` or `https`).
    #[serde(default)]
    pub proxy_scheme: Option<String>,
    /// Default template ID (e.g. from `cubemastercli tpl create-from-image`).
    #[serde(default = "default_template_id")]
    pub default_template_id: String,
    /// Default sandbox timeout in seconds.
    #[serde(default = "default_timeout_secs")]
    pub default_timeout_secs: u64,
    /// Default working directory inside the sandbox.
    #[serde(default = "default_workdir")]
    pub default_workdir: String,
    /// Process user inside the sandbox (`root` or `user`).
    #[serde(default = "default_process_user")]
    pub process_user: String,
    /// Allow outbound internet access by default.
    #[serde(default)]
    pub allow_internet_access: bool,
}

fn default_domain() -> String {
    "cube.app".into()
}
fn default_proxy_port() -> u16 {
    80
}
fn default_template_id() -> String {
    "base".into()
}
fn default_timeout_secs() -> u64 {
    600
}
fn default_workdir() -> String {
    "/workspace".into()
}
fn default_process_user() -> String {
    "root".into()
}

impl Default for CubeSandboxConfig {
    fn default() -> Self {
        Self {
            api_url: "http://127.0.0.1:3000".into(),
            api_key: None,
            domain: default_domain(),
            proxy_node_ip: None,
            proxy_port: default_proxy_port(),
            proxy_scheme: None,
            default_template_id: default_template_id(),
            default_timeout_secs: default_timeout_secs(),
            default_workdir: default_workdir(),
            process_user: default_process_user(),
            allow_internet_access: false,
        }
    }
}

#[derive(Debug, Deserialize)]
struct CubeCreateResponse {
    #[serde(rename = "sandboxID")]
    sandbox_id: String,
    #[serde(rename = "templateID", default)]
    template_id: Option<String>,
    #[serde(rename = "envdAccessToken", default)]
    envd_access_token: Option<String>,
    #[serde(default)]
    domain: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CubeSandboxInfo {
    #[serde(rename = "sandboxID")]
    sandbox_id: String,
    #[serde(rename = "templateID", default)]
    template_id: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
}

/// CubeSandbox / E2B-compatible hardware-isolated MicroVM provider.
pub struct CubeSandboxProvider {
    provider_id: String,
    display_name: String,
    config: CubeSandboxConfig,
    http: reqwest::Client,
    instances: Arc<RwLock<BTreeMap<String, SandboxInstance>>>,
}

impl CubeSandboxProvider {
    pub fn new(config: CubeSandboxConfig) -> SandboxProviderResult<Self> {
        Self::with_identity("cubesandbox", "CubeSandbox (MicroVM / E2B)", config)
    }

    pub fn with_identity(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        config: CubeSandboxConfig,
    ) -> SandboxProviderResult<Self> {
        if config.api_url.trim().is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "cubesandbox api_url must not be empty".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        Ok(Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            config,
            http,
            instances: Arc::new(RwLock::new(BTreeMap::new())),
        })
    }

    fn api_url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.config.api_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    fn control_headers(&self) -> SandboxProviderResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        if let Some(key) = self
            .config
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

    fn envd_route(&self, sandbox_id: &str, domain_override: Option<&str>) -> (String, String) {
        let domain = domain_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.config.domain.as_str());
        let virtual_host = format!("49983-{sandbox_id}.{domain}");
        let scheme = self
            .config
            .proxy_scheme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if self.config.proxy_port == 443 {
                "https"
            } else {
                "http"
            });
        if let Some(proxy_ip) = self
            .config
            .proxy_node_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let base = format!("{scheme}://{proxy_ip}:{}", self.config.proxy_port);
            (base, virtual_host)
        } else {
            let base = format!("{scheme}://{virtual_host}");
            (base, virtual_host)
        }
    }

    fn envd_headers(
        &self,
        virtual_host: &str,
        access_token: Option<&str>,
    ) -> SandboxProviderResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        if self
            .config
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
            if let Ok(resp) = self
                .http
                .get(&health_url)
                .headers(headers.clone())
                .timeout(Duration::from_secs(2))
                .send()
                .await
            {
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

    fn shell_quote(arg: &str) -> String {
        if arg.is_empty() {
            return "''".to_string();
        }
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }

    fn build_shell_command(req: &SandboxExecRequest) -> String {
        if (req.command == "sh" || req.command == "bash" || req.command == "/bin/bash")
            && req.args.len() == 2
            && req.args[0] == "-c"
        {
            return req.args[1].clone();
        }
        let mut parts = Vec::with_capacity(req.args.len() + 1);
        parts.push(Self::shell_quote(&req.command));
        for arg in &req.args {
            parts.push(Self::shell_quote(arg));
        }
        parts.join(" ")
    }

    fn normalize_sandbox_path(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." {
            return self.config.default_workdir.clone();
        }
        if trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!(
                "{}/{}",
                self.config.default_workdir.trim_end_matches('/'),
                trimmed.trim_start_matches("./")
            )
        }
    }

    fn parse_envd_process_response(body: &str) -> (i32, String, String) {
        // Supports both JSON unary response and NDJSON / Connect stream events from envd.
        if let Ok(val) = serde_json::from_str::<Value>(body) {
            if let Some(exit_code) = val.get("exitCode").and_then(Value::as_i64) {
                let stdout = val
                    .get("stdout")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let stderr = val
                    .get("stderr")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                return (exit_code as i32, stdout, stderr);
            }
        }
        let mut stdout = String::new();
        let mut stderr = String::new();
        let mut exit_code = 0i32;
        for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(ev) = serde_json::from_str::<Value>(line) {
                if let Some(data) = ev.get("event").and_then(|e| e.get("data")) {
                    if let Some(b64) = data.get("stdout").and_then(Value::as_str) {
                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                            stdout.push_str(&String::from_utf8_lossy(&bytes));
                        } else {
                            stdout.push_str(b64);
                        }
                    }
                    if let Some(b64) = data.get("stderr").and_then(Value::as_str) {
                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                            stderr.push_str(&String::from_utf8_lossy(&bytes));
                        } else {
                            stderr.push_str(b64);
                        }
                    }
                }
                if let Some(end) = ev.get("event").and_then(|e| e.get("end")) {
                    if let Some(code) = end.get("exitCode").and_then(Value::as_i64) {
                        exit_code = code as i32;
                    }
                }
            }
        }
        (exit_code, stdout, stderr)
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
        let started = now_ms();
        let headers = self.control_headers()?;
        let url = self.api_url("/sandboxes");
        let resp = self
            .http
            .get(&url)
            .headers(headers)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
        let latency_ms = now_ms().saturating_sub(started);
        match resp {
            Ok(r) if r.status().is_success() => Ok(ProviderHealth {
                provider_id: self.provider_id.clone(),
                healthy: true,
                latency_ms,
                message: format!("CubeAPI reachable at {}", self.config.api_url),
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
        let template_id = spec
            .template_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.config.default_template_id.clone());
        let timeout = spec
            .timeout_secs
            .unwrap_or(self.config.default_timeout_secs);
        let mut metadata = spec.metadata.clone();
        metadata.insert("agistack_tenant".into(), spec.tenant_id.clone());
        metadata.insert("agistack_session".into(), spec.session_id.clone());

        let payload = json!({
            "templateID": template_id,
            "timeout": timeout,
            "metadata": metadata,
            "envVars": spec.env_vars,
            "allowInternetAccess": spec.allow_internet_access || self.config.allow_internet_access,
        });

        let headers = self.control_headers()?;
        let resp = self
            .http
            .post(self.api_url("/sandboxes"))
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(SandboxProviderError::Unavailable(
                self.provider_id.clone(),
                format!("POST /sandboxes failed ({status}): {text}"),
            ));
        }

        let created: CubeCreateResponse = resp
            .json()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let (envd_base, virtual_host) =
            self.envd_route(&created.sandbox_id, created.domain.as_deref());
        let envd_headers =
            self.envd_headers(&virtual_host, created.envd_access_token.as_deref())?;
        self.wait_envd_ready(&envd_base, &envd_headers).await?;

        let now = now_ms();
        let instance = SandboxInstance {
            sandbox_id: created.sandbox_id.clone(),
            provider_id: self.provider_id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: created.template_id.unwrap_or(template_id),
            state: SandboxState::Running,
            workdir: spec
                .workdir
                .unwrap_or_else(|| self.config.default_workdir.clone()),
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
        let headers = self.control_headers()?;
        let resp = self
            .http
            .get(self.api_url(&format!("/sandboxes/{sandbox_id}")))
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
        let info: CubeSandboxInfo = resp
            .json()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        let state = match info.state.as_deref() {
            Some("paused") => SandboxState::Paused,
            Some("stopped") => SandboxState::Stopped,
            _ => SandboxState::Running,
        };
        let (envd_base, _) = self.envd_route(&info.sandbox_id, None);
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
                .unwrap_or_else(|| self.config.default_template_id.clone()),
            state,
            workdir: self.config.default_workdir.clone(),
            access_token: None,
            endpoint: Some(envd_base),
            created_at_ms: now,
            last_used_at_ms: now,
        }))
    }

    async fn pause_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let headers = self.control_headers()?;
        let resp = self
            .http
            .post(self.api_url(&format!("/sandboxes/{sandbox_id}/pause")))
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(SandboxProviderError::Execution(format!(
                "pause sandbox '{sandbox_id}' failed ({})",
                resp.status()
            )));
        }
        if let Ok(mut guard) = self.instances.write() {
            if let Some(inst) = guard.get_mut(sandbox_id) {
                inst.state = SandboxState::Paused;
            }
        }
        Ok(())
    }

    async fn resume_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<SandboxInstance> {
        let headers = self.control_headers()?;
        let resp = self
            .http
            .post(self.api_url(&format!("/sandboxes/{sandbox_id}/resume")))
            .headers(headers)
            .json(&json!({ "timeout": self.config.default_timeout_secs }))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(SandboxProviderError::Execution(format!(
                "resume sandbox '{sandbox_id}' failed ({})",
                resp.status()
            )));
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
        let headers = self.control_headers()?;
        let resp = self
            .http
            .delete(self.api_url(&format!("/sandboxes/{sandbox_id}")))
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() && resp.status().as_u16() != 404 {
            return Err(SandboxProviderError::Execution(format!(
                "delete sandbox '{sandbox_id}' failed ({})",
                resp.status()
            )));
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
        let inst = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let (envd_base, virtual_host) = self.envd_route(sandbox_id, None);
        let headers = self.envd_headers(&virtual_host, inst.access_token.as_deref())?;
        let shell_cmd = Self::build_shell_command(&req);
        let cwd = req
            .cwd
            .as_deref()
            .map(|c| self.normalize_sandbox_path(c))
            .unwrap_or_else(|| inst.workdir.clone());
        let timeout_ms = req.timeout_ms.unwrap_or(30_000).clamp(500, 300_000);
        let started = now_ms();

        let body = json!({
            "process": {
                "cmd": "/bin/bash",
                "args": ["-l", "-c", shell_cmd],
                "envs": req.extra_env,
                "cwd": cwd,
            },
            "user": self.config.process_user,
        });

        let url = format!("{}/process.Process/Start", envd_base.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .headers(headers)
            .timeout(Duration::from_millis(timeout_ms))
            .json(&body)
            .send()
            .await;

        let duration_ms = now_ms().saturating_sub(started);
        match resp {
            Ok(r) if r.status().is_success() => {
                let text = r
                    .text()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                let (exit_code, stdout, stderr) = Self::parse_envd_process_response(&text);
                Ok(SandboxExecResult {
                    exit_code,
                    stdout,
                    stderr,
                    timed_out: false,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    cancelled: false,
                    duration_ms,
                    backend: Some(self.provider_id.clone()),
                    denial: None,
                })
            }
            Ok(r) => {
                let status = r.status();
                let err_body = r.text().await.unwrap_or_default();
                Err(SandboxProviderError::Execution(format!(
                    "envd process start failed ({status}): {err_body}"
                )))
            }
            Err(e) if e.is_timeout() => Ok(SandboxExecResult {
                exit_code: 124,
                stdout: String::new(),
                stderr: format!("command timed out after {timeout_ms}ms"),
                timed_out: true,
                duration_ms,
                backend: Some(self.provider_id.clone()),
                ..Default::default()
            }),
            Err(e) => Err(SandboxProviderError::Transport(e.to_string())),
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
