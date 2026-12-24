//! Public wire DTOs for `agistack.cloud-sandbox`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

fn default_persistence_mode_wire() -> String {
    "ephemeral_local_dev".into()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct SandboxProviderCapabilitiesDto {
    pub hardware_isolated: bool,
    pub supports_pause_resume: bool,
    pub supports_snapshots: bool,
    pub supports_remote_fs: bool,
    pub supports_egress_policy: bool,
    pub supports_persistent_session: bool,
    #[serde(default)]
    pub supports_volumes: bool,
    #[serde(default)]
    pub supports_durable_workspace: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct SandboxProviderSummaryDto {
    pub provider_id: String,
    pub display_name: String,
    pub active: bool,
    pub capabilities: SandboxProviderCapabilitiesDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct CloudSandboxStatusDto {
    pub active_provider: String,
    pub effective_provider: String,
    pub fallback_provider: Option<String>,
    pub fallback_enabled: bool,
    pub degraded: bool,
    pub fallback_reason: Option<String>,
    pub display_name: String,
    pub lifecycle: String,
    #[serde(default = "default_persistence_mode_wire")]
    pub persistence_mode: String,
    #[serde(default)]
    pub durable_workspace_supported: bool,
    pub idle_timeout_secs: u64,
    pub allow_internet_access: bool,
    pub remote_fs_enabled: bool,
    pub cubesandbox_api_url: String,
    pub cubesandbox_domain: String,
    pub cubesandbox_proxy_node_ip: String,
    pub cubesandbox_proxy_port: u16,
    pub cubesandbox_template_id: String,
    pub cubesandbox_has_api_key: bool,
    pub docker_image: String,
    pub active_sandbox_count: usize,
    pub capabilities: SandboxProviderCapabilitiesDto,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ConfigureCloudSandboxRequest {
    #[serde(default)]
    pub active_provider: Option<String>,
    #[serde(default)]
    pub fallback_provider: Option<String>,
    #[serde(default)]
    pub fallback_enabled: Option<bool>,
    #[serde(default)]
    pub lifecycle: Option<String>,
    #[serde(default)]
    pub persistence_mode: Option<String>,
    #[serde(default)]
    pub idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pub allow_internet_access: Option<bool>,
    #[serde(default)]
    pub cubesandbox_api_url: Option<String>,
    #[serde(default)]
    pub cubesandbox_domain: Option<String>,
    #[serde(default)]
    pub cubesandbox_proxy_node_ip: Option<String>,
    #[serde(default)]
    pub cubesandbox_proxy_port: Option<u16>,
    #[serde(default)]
    pub cubesandbox_template_id: Option<String>,
    #[serde(default)]
    pub cubesandbox_api_key: Option<String>,
    #[serde(default)]
    pub docker_image: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct TestCloudSandboxResponse {
    pub provider_id: String,
    pub healthy: bool,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct CloudSandboxInstanceDto {
    pub sandbox_id: String,
    pub provider_id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub template_id: String,
    pub state: String,
    pub workdir: String,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
}
