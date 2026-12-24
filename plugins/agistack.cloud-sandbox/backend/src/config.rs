//! Runtime configuration, persistence mapping, and DTO helpers for `agistack.cloud-sandbox`.

use agistack_cloud_sandbox_contracts::{
    CloudSandboxInstanceDto, ConfigureCloudSandboxRequest, SandboxProviderCapabilitiesDto,
};
use agistack_sandbox_provider::{
    SandboxLifecycleMode, SandboxProviderCapabilities, SessionSandboxConfig, SessionSandboxLease,
    WorkspacePersistenceMode, DEFAULT_FALLBACK_COOLDOWN_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const SECRET_CUBESANDBOX_API_KEY: &str = "cubesandbox_api_key";
pub(crate) const STORAGE_KEY_RUNTIME_CONFIG: &str = "runtime_config";

fn default_active_provider() -> String {
    "cubesandbox".into()
}
fn default_fallback_provider() -> Option<String> {
    Some("docker".into())
}
fn default_fallback_enabled() -> bool {
    true
}
fn default_lifecycle() -> String {
    "per_session".into()
}
fn default_persistence_mode() -> String {
    "ephemeral_local_dev".into()
}

pub(crate) fn persistence_mode_wire_str(mode: WorkspacePersistenceMode) -> &'static str {
    match mode {
        WorkspacePersistenceMode::DurableVolume => "durable_volume",
        WorkspacePersistenceMode::EphemeralLocalDev => "ephemeral_local_dev",
    }
}

pub(crate) fn parse_persistence_mode(raw: &str) -> Result<WorkspacePersistenceMode, String> {
    WorkspacePersistenceMode::parse(raw).ok_or_else(|| {
        format!(
            "invalid persistence_mode '{}'; expected 'durable_volume' or 'ephemeral_local_dev'",
            raw.trim()
        )
    })
}
fn default_idle_timeout_secs() -> u64 {
    600
}
fn default_cubesandbox_api_url() -> String {
    "http://127.0.0.1:3000".into()
}
fn default_cubesandbox_domain() -> String {
    "cube.app".into()
}
fn default_cubesandbox_proxy_port() -> u16 {
    80
}
fn default_cubesandbox_template_id() -> String {
    "base".into()
}
fn default_docker_image() -> String {
    "agistack/execd:latest".into()
}

/// Persisted non-secret runtime configuration for `agistack.cloud-sandbox`.
/// Never contains `cubesandbox_api_key` (stored exclusively in `ApplicationCredentialVault`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CloudSandboxRuntimeConfig {
    #[serde(default = "default_active_provider")]
    pub active_provider: String,
    #[serde(default = "default_fallback_provider")]
    pub fallback_provider: Option<String>,
    #[serde(default = "default_fallback_enabled")]
    pub fallback_enabled: bool,
    #[serde(default = "default_lifecycle")]
    pub lifecycle: String,
    #[serde(default = "default_persistence_mode")]
    pub persistence_mode: String,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default)]
    pub allow_internet_access: bool,
    #[serde(default = "default_cubesandbox_api_url")]
    pub cubesandbox_api_url: String,
    #[serde(default = "default_cubesandbox_domain")]
    pub cubesandbox_domain: String,
    #[serde(default)]
    pub cubesandbox_proxy_node_ip: String,
    #[serde(default = "default_cubesandbox_proxy_port")]
    pub cubesandbox_proxy_port: u16,
    #[serde(default = "default_cubesandbox_template_id")]
    pub cubesandbox_template_id: String,
    #[serde(default = "default_docker_image")]
    pub docker_image: String,
}

impl Default for CloudSandboxRuntimeConfig {
    fn default() -> Self {
        Self {
            active_provider: default_active_provider(),
            fallback_provider: default_fallback_provider(),
            fallback_enabled: default_fallback_enabled(),
            lifecycle: default_lifecycle(),
            persistence_mode: default_persistence_mode(),
            idle_timeout_secs: default_idle_timeout_secs(),
            allow_internet_access: false,
            cubesandbox_api_url: default_cubesandbox_api_url(),
            cubesandbox_domain: default_cubesandbox_domain(),
            cubesandbox_proxy_node_ip: String::new(),
            cubesandbox_proxy_port: default_cubesandbox_proxy_port(),
            cubesandbox_template_id: default_cubesandbox_template_id(),
            docker_image: default_docker_image(),
        }
    }
}

impl CloudSandboxRuntimeConfig {
    pub(crate) fn from_settings(val: &Value, default_docker_image: &str) -> Self {
        let mut cfg = Self {
            docker_image: default_docker_image.to_string(),
            ..Default::default()
        };
        cfg.apply_json_overlay(val);
        cfg
    }

    pub(crate) fn apply_stored_json(&mut self, val: &Value) {
        self.apply_json_overlay(val);
    }

    fn apply_json_overlay(&mut self, val: &Value) {
        if let Some(s) = val.get("active_provider").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.active_provider = s.trim().to_ascii_lowercase();
            }
        }
        if let Some(raw_fb) = val.get("fallback_provider") {
            if raw_fb.is_null() {
                self.fallback_provider = None;
            } else if let Some(s) = raw_fb.as_str() {
                let trimmed = s.trim().to_ascii_lowercase();
                self.fallback_provider = (!trimmed.is_empty()).then_some(trimmed);
            }
        }
        if let Some(b) = val.get("fallback_enabled").and_then(Value::as_bool) {
            self.fallback_enabled = b;
        }
        if let Some(s) = val.get("lifecycle").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.lifecycle = s.trim().to_ascii_lowercase();
            }
        }
        if let Some(raw_pm) = val.get("persistence_mode") {
            if !raw_pm.is_null() {
                self.persistence_mode = raw_pm
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| raw_pm.to_string());
            }
        }
        if let Some(n) = val.get("idle_timeout_secs").and_then(Value::as_u64) {
            self.idle_timeout_secs = n.clamp(30, 86_400);
        }
        if let Some(b) = val.get("allow_internet_access").and_then(Value::as_bool) {
            self.allow_internet_access = b;
        }
        if let Some(s) = val.get("cubesandbox_api_url").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.cubesandbox_api_url = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("cubesandbox_domain").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.cubesandbox_domain = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("cubesandbox_proxy_node_ip").and_then(Value::as_str) {
            self.cubesandbox_proxy_node_ip = s.trim().to_string();
        }
        if let Some(n) = val.get("cubesandbox_proxy_port").and_then(Value::as_u64) {
            self.cubesandbox_proxy_port = (n as u16).max(1);
        }
        if let Some(s) = val.get("cubesandbox_template_id").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.cubesandbox_template_id = s.trim().to_string();
            }
        }
        if let Some(s) = val.get("docker_image").and_then(Value::as_str) {
            if !s.trim().is_empty() {
                self.docker_image = s.trim().to_string();
            }
        }
    }

    pub(crate) fn apply_configure_request(&mut self, body: &ConfigureCloudSandboxRequest) {
        if let Some(v) = &body.active_provider {
            self.active_provider = v.trim().to_ascii_lowercase();
        }
        if let Some(v) = &body.fallback_provider {
            let trimmed = v.trim().to_ascii_lowercase();
            self.fallback_provider = (!trimmed.is_empty()).then_some(trimmed);
        }
        if let Some(v) = body.fallback_enabled {
            self.fallback_enabled = v;
        }
        if let Some(v) = &body.lifecycle {
            self.lifecycle = v.trim().to_ascii_lowercase();
        }
        if let Some(v) = &body.persistence_mode {
            self.persistence_mode = v.trim().to_ascii_lowercase();
        }
        if let Some(v) = body.idle_timeout_secs {
            self.idle_timeout_secs = v.clamp(30, 86_400);
        }
        if let Some(v) = body.allow_internet_access {
            self.allow_internet_access = v;
        }
        if let Some(v) = &body.cubesandbox_api_url {
            self.cubesandbox_api_url = v.trim().to_string();
        }
        if let Some(v) = &body.cubesandbox_domain {
            self.cubesandbox_domain = v.trim().to_string();
        }
        if let Some(v) = &body.cubesandbox_proxy_node_ip {
            self.cubesandbox_proxy_node_ip = v.trim().to_string();
        }
        if let Some(v) = body.cubesandbox_proxy_port {
            self.cubesandbox_proxy_port = v.max(1);
        }
        if let Some(v) = &body.cubesandbox_template_id {
            self.cubesandbox_template_id = v.trim().to_string();
        }
        if let Some(v) = &body.docker_image {
            self.docker_image = v.trim().to_string();
        }
    }

    pub(crate) fn resolved_persistence_mode(&self) -> Result<WorkspacePersistenceMode, String> {
        parse_persistence_mode(&self.persistence_mode)
    }

    pub(crate) fn normalize_for_mode(&mut self, mode: WorkspacePersistenceMode) {
        self.persistence_mode = persistence_mode_wire_str(mode).to_string();
        if mode == WorkspacePersistenceMode::DurableVolume {
            self.fallback_enabled = false;
            self.fallback_provider = None;
        }
    }

    pub(crate) fn build_session_config(&self) -> SessionSandboxConfig {
        SessionSandboxConfig {
            lifecycle: SandboxLifecycleMode::parse(&self.lifecycle),
            idle_timeout_secs: self.idle_timeout_secs,
            default_template_id: if self.active_provider == "cubesandbox" {
                Some(self.cubesandbox_template_id.clone())
            } else if self.active_provider == "docker" {
                Some(self.docker_image.clone())
            } else {
                None
            },
            allow_internet_access: self.allow_internet_access,
            fallback_provider: self.fallback_provider.clone(),
            fallback_enabled: self.fallback_enabled,
            fallback_cooldown_ms: DEFAULT_FALLBACK_COOLDOWN_MS,
        }
    }
}

pub(crate) fn map_caps(c: SandboxProviderCapabilities) -> SandboxProviderCapabilitiesDto {
    SandboxProviderCapabilitiesDto {
        hardware_isolated: c.hardware_isolated,
        supports_pause_resume: c.supports_pause_resume,
        supports_snapshots: c.supports_snapshots,
        supports_remote_fs: c.supports_remote_fs,
        supports_egress_policy: c.supports_egress_policy,
        supports_persistent_session: c.supports_persistent_session,
        supports_volumes: c.supports_volumes,
        supports_durable_workspace: c.supports_durable_workspace,
    }
}

pub(crate) fn map_lease(l: SessionSandboxLease) -> CloudSandboxInstanceDto {
    let state = serde_json::to_value(l.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "running".into());
    CloudSandboxInstanceDto {
        sandbox_id: l.sandbox_id,
        provider_id: l.provider_id,
        tenant_id: l.tenant_id,
        session_id: l.session_id,
        template_id: l.template_id,
        state,
        workdir: l.workdir,
        created_at_ms: l.created_at_ms,
        last_used_at_ms: l.last_used_at_ms,
    }
}
