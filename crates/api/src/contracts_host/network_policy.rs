//! Global network security policy wire contracts exported via `ts-rs`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct GlobalNetworkPolicyConfigDto {
    /// Policy mode: "unrestricted" (default), "strict", or "custom".
    pub mode: String,
    pub allow_loopback: bool,
    pub allow_private_ips: bool,
    pub allow_synthetic_dns: bool,
    pub allow_special_ips: bool,
    pub allow_redirects: bool,
    pub allow_system_proxy: bool,
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub blocked_hosts: Vec<String>,
}

impl From<agistack_net_guard::GlobalNetworkPolicyConfig> for GlobalNetworkPolicyConfigDto {
    fn from(cfg: agistack_net_guard::GlobalNetworkPolicyConfig) -> Self {
        Self {
            mode: crate::network_policy::mode_to_str(cfg.mode).to_string(),
            allow_loopback: cfg.allow_loopback,
            allow_private_ips: cfg.allow_private_ips,
            allow_synthetic_dns: cfg.allow_synthetic_dns,
            allow_special_ips: cfg.allow_special_ips,
            allow_redirects: cfg.allow_redirects,
            allow_system_proxy: cfg.allow_system_proxy,
            allowed_hosts: cfg.allowed_hosts,
            blocked_hosts: cfg.blocked_hosts,
        }
    }
}

impl TryFrom<GlobalNetworkPolicyConfigDto> for agistack_net_guard::GlobalNetworkPolicyConfig {
    type Error = String;

    fn try_from(dto: GlobalNetworkPolicyConfigDto) -> Result<Self, Self::Error> {
        Ok(Self {
            mode: crate::network_policy::parse_mode(&dto.mode)?,
            allow_loopback: dto.allow_loopback,
            allow_private_ips: dto.allow_private_ips,
            allow_synthetic_dns: dto.allow_synthetic_dns,
            allow_special_ips: dto.allow_special_ips,
            allow_redirects: dto.allow_redirects,
            allow_system_proxy: dto.allow_system_proxy,
            allowed_hosts: dto.allowed_hosts,
            blocked_hosts: dto.blocked_hosts,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct GlobalNetworkPolicyDto {
    pub profile: String,
    pub can_manage: bool,
    pub revision: u32,
    pub policy: GlobalNetworkPolicyConfigDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UpdateGlobalNetworkPolicyRequest {
    pub revision: u32,
    pub policy: GlobalNetworkPolicyConfigDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TestGlobalNetworkPolicyRequest {
    pub url: String,
    #[serde(default)]
    pub policy: Option<GlobalNetworkPolicyConfigDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TestGlobalNetworkPolicyResponse {
    pub allowed: bool,
    pub reason: Option<String>,
    pub resolved_addresses: Vec<String>,
}
