//! Host Admin, Identity (Tenants/Users/Memberships), Permissions, Event Bus,
//! Dynamic Route Table, and UI Assembly wire contracts exported strictly via `ts-rs`.

use agistack_plugins::{
    PluginPermissionsUpdateResult, UiAssemblyCommand, UiAssemblySlot, UiAssemblyView,
};
use agistack_runtime::{
    CatalogPermissionEntry, EventAuditEntry, PluginRouteSpec, PluginUiCommandSpec,
    PluginUiRenderer, PluginUiSlotSpec, PluginUiViewSpec, PrincipalContext, RegisteredRouteInfo,
    RouteAuthMode, SecurityAuditRecord, SettingsScope, TopicCatalogEntry, TopicKind,
};
use agistack_vault_auth::{ApiKeySummary, TenantMembershipRecord, TenantRecord, UserRecord};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct HealthResponse {
    pub status: String,
    pub profile: String,
    pub version: String,
    pub active_capabilities: Vec<String>,
    pub active_plugins: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AuthLoginRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AuthLoginResponse {
    pub token: String,
    pub user_id: String,
    pub email: String,
    pub tenant_id: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MintApiKeyRequest {
    pub label: String,
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MintApiKeyResponse {
    pub key_id: String,
    pub prefix: String,
    pub plaintext_key: String,
    pub label: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PrincipalDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub project_id: Option<String>,
    pub tenant_id: String,
    pub user_id: String,
    pub email: String,
    pub role: String,
    pub permissions: Vec<String>,
    pub auth_method: String,
}

impl From<PrincipalContext> for PrincipalDto {
    fn from(p: PrincipalContext) -> Self {
        Self {
            project_id: None,
            tenant_id: p.tenant_id,
            user_id: p.user_id,
            email: p.email,
            role: p.role,
            permissions: p.permissions.into_iter().collect(),
            auth_method: p.auth_method,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct WsTicketResponse {
    pub ticket: String,
    #[ts(type = "number")]
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TenantDto {
    pub id: String,
    pub name: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<TenantRecord> for TenantDto {
    fn from(r: TenantRecord) -> Self {
        Self {
            id: r.id,
            name: r.name,
            created_at_ms: r.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CreateTenantRequest {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UserDto {
    pub id: String,
    pub email: String,
    pub display_name: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<UserRecord> for UserDto {
    fn from(r: UserRecord) -> Self {
        Self {
            id: r.id,
            email: r.email,
            display_name: r.display_name,
            created_at_ms: r.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CreateUserRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
    pub tenant_id: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct MembershipDto {
    pub tenant_id: String,
    pub user_id: String,
    pub email: String,
    pub role: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<TenantMembershipRecord> for MembershipDto {
    fn from(r: TenantMembershipRecord) -> Self {
        Self {
            tenant_id: r.tenant_id,
            user_id: r.user_id,
            email: r.email,
            role: r.role.as_str().to_string(),
            created_at_ms: r.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AssignMembershipRequest {
    pub user_id: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ApiKeySummaryDto {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub label: String,
    pub key_prefix: String,
    pub role: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<ApiKeySummary> for ApiKeySummaryDto {
    fn from(k: ApiKeySummary) -> Self {
        Self {
            id: k.id,
            tenant_id: k.tenant_id,
            user_id: k.user_id,
            label: k.label,
            key_prefix: k.key_prefix,
            role: k.role.as_str().to_string(),
            created_at_ms: k.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PermissionCatalogDto {
    pub id: String,
    pub owner: String,
    pub description: String,
    pub default_roles: Vec<String>,
}

impl From<CatalogPermissionEntry> for PermissionCatalogDto {
    fn from(e: CatalogPermissionEntry) -> Self {
        Self {
            id: e.id,
            owner: e.owner,
            description: e.description,
            default_roles: e.default_roles,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SecurityAuditDto {
    #[ts(type = "number")]
    pub seq: u64,
    pub plugin_id: String,
    pub tenant_id: String,
    pub capability: String,
    pub allowed: bool,
    pub reason: String,
}

impl From<SecurityAuditRecord> for SecurityAuditDto {
    fn from(r: SecurityAuditRecord) -> Self {
        Self {
            seq: r.seq,
            plugin_id: r.plugin_id,
            tenant_id: r.tenant_id,
            capability: r.capability,
            allowed: r.allowed,
            reason: r.reason,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UpdatePluginPermissionsRequest {
    pub granted_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub expected_patch_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UpdatePluginPermissionsResponse {
    pub plugin_id: String,
    pub granted_permissions: Vec<String>,
    pub reloaded: bool,
}

impl From<PluginPermissionsUpdateResult> for UpdatePluginPermissionsResponse {
    fn from(r: PluginPermissionsUpdateResult) -> Self {
        Self {
            plugin_id: r.plugin_id,
            granted_permissions: r.granted_permissions,
            reloaded: r.reloaded,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct EventCatalogDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(
        optional,
        type = "'emit' | 'parallel' | 'serial' | 'bail' | 'waterfall'"
    )]
    pub mode: Option<agistack_runtime::DispatchMode>,
    pub topic: String,
    pub kind: String,
    pub owner_plugin: String,
    pub description: String,
    #[ts(type = "Record<string, unknown> | null")]
    pub schema: Option<Value>,
}

impl From<TopicCatalogEntry> for EventCatalogDto {
    fn from(e: TopicCatalogEntry) -> Self {
        Self {
            mode: e.mode,
            topic: e.topic,
            kind: format_topic_kind(e.kind).to_string(),
            owner_plugin: e.owner_plugin,
            description: e.description,
            schema: e.schema,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct EventAuditDto {
    #[ts(type = "number")]
    pub seq: u64,
    pub event_id: String,
    pub topic: String,
    pub kind: String,
    pub source_plugin: String,
    pub tenant_id: String,
    pub user_id: String,
    pub delivered_count: usize,
    #[ts(type = "number")]
    pub duration_ms: u64,
    pub error: Option<String>,
    pub payload_preview: String,
}

impl From<EventAuditEntry> for EventAuditDto {
    fn from(e: EventAuditEntry) -> Self {
        Self {
            seq: e.seq,
            event_id: e.event_id,
            topic: e.topic,
            kind: format_topic_kind(e.kind).to_string(),
            source_plugin: e.source_plugin,
            tenant_id: e.tenant_id,
            user_id: e.user_id,
            delivered_count: e.delivered_count,
            duration_ms: e.duration_ms,
            error: e.error,
            payload_preview: e.payload_preview,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct EventStreamFrameDto {
    #[ts(type = "number")]
    pub seq: u64,
    pub event_id: String,
    pub topic: String,
    pub source_plugin: String,
    pub tenant_id: String,
    pub trace_id: String,
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    #[ts(type = "Record<string, unknown>")]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PublishEventRequest {
    pub topic: String,
    #[ts(type = "Record<string, unknown>")]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct RegisteredRouteDto {
    #[ts(type = "\"unary\" | \"sse_stream\" | \"duplex_ws\"")]
    pub response_mode: String,
    pub plugin_id: String,
    pub method: String,
    pub relative_path: String,
    pub full_path: String,
    pub auth: String,
    pub permission: Option<String>,
    pub description: String,
}

impl From<RegisteredRouteInfo> for RegisteredRouteDto {
    fn from(r: RegisteredRouteInfo) -> Self {
        Self {
            plugin_id: r.plugin_id,
            method: r.method,
            relative_path: r.relative_path,
            full_path: r.full_path,
            response_mode: r.response_mode.as_str().into(),
            auth: format_auth_mode(r.auth).to_string(),
            permission: r.permission,
            description: r.description,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginRouteSpecDto {
    #[ts(type = "\"unary\" | \"sse_stream\" | \"duplex_ws\"")]
    pub response_mode: String,
    pub method: String,
    pub path: String,
    pub auth: String,
    pub permission: Option<String>,
    pub description: String,
}

impl From<PluginRouteSpec> for PluginRouteSpecDto {
    fn from(r: PluginRouteSpec) -> Self {
        Self {
            method: r.method,
            path: r.path,
            response_mode: r.response_mode.as_str().into(),
            auth: format_auth_mode(r.auth).to_string(),
            permission: r.permission,
            description: r.description,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginUiViewDto {
    pub id: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub nav_group: String,
    pub order: i32,
    #[ts(type = "\"standard\" | \"fullscreen\"")]
    pub chrome: String,
    pub renderer: String,
    pub entry: Option<String>,
    #[ts(type = "Record<string, unknown> | null")]
    pub declarative_spec: Option<Value>,
}

impl From<PluginUiViewSpec> for PluginUiViewDto {
    fn from(v: PluginUiViewSpec) -> Self {
        Self {
            id: v.id,
            title: v.title,
            description: v.description,
            icon: v.icon,
            nav_group: v.nav_group,
            order: v.order,
            chrome: v.chrome.as_str().to_string(),
            renderer: format_renderer(v.renderer).to_string(),
            entry: v.entry,
            declarative_spec: v.declarative_spec,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginUiCommandDto {
    pub id: String,
    pub title: String,
    pub keywords: Vec<String>,
    pub view_id: Option<String>,
    pub event_topic: Option<String>,
}

impl From<PluginUiCommandSpec> for PluginUiCommandDto {
    fn from(c: PluginUiCommandSpec) -> Self {
        Self {
            id: c.id,
            title: c.title,
            keywords: c.keywords,
            view_id: c.view_id,
            event_topic: c.event_topic,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiAssemblyViewDto {
    pub plugin_id: String,
    pub plugin_name: String,
    pub full_view_id: String,
    pub view: PluginUiViewDto,
    pub asset_url: Option<String>,
    pub module_url: Option<String>,
}

impl From<UiAssemblyView> for UiAssemblyViewDto {
    fn from(v: UiAssemblyView) -> Self {
        Self {
            plugin_id: v.plugin_id,
            plugin_name: v.plugin_name,
            full_view_id: v.full_view_id,
            view: v.view.into(),
            asset_url: v.asset_url,
            module_url: v.module_url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiAssemblySlotDto {
    pub plugin_id: String,
    pub slot: String,
    pub id: String,
    pub title: String,
    pub description: String,
    pub order: i32,
    pub badge: Option<String>,
    pub renderer: String,
    pub action_view: Option<String>,
    pub action_event: Option<String>,
    #[ts(type = "'root' | 'session' | 'session_maybe'")]
    pub scope: agistack_runtime::manifest::PluginUiSlotScope,
    pub entry: Option<String>,
    pub export_name: Option<String>,
    pub match_key: Option<String>,
    pub module_url: Option<String>,
    pub asset_url: Option<String>,
}

impl From<UiAssemblySlot> for UiAssemblySlotDto {
    fn from(s: UiAssemblySlot) -> Self {
        Self {
            plugin_id: s.plugin_id,
            slot: s.slot.slot,
            id: s.slot.id,
            title: s.slot.title,
            description: s.slot.description,
            order: s.slot.order,
            badge: s.slot.badge,
            renderer: format_renderer(s.slot.renderer).to_string(),
            action_view: s.slot.action_view,
            action_event: s.slot.action_event,
            scope: s.slot.scope,
            entry: s.slot.entry,
            export_name: s.slot.export_name,
            match_key: s.slot.match_key,
            module_url: s.module_url,
            asset_url: s.asset_url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiAssemblyCommandDto {
    pub plugin_id: String,
    pub command: PluginUiCommandDto,
}

impl From<UiAssemblyCommand> for UiAssemblyCommandDto {
    fn from(c: UiAssemblyCommand) -> Self {
        Self {
            plugin_id: c.plugin_id,
            command: c.command.into(),
        }
    }
}

mod assembly;
pub use assembly::{UiAssemblyDto, UiAssemblySettingsSectionDto, UiHostAccessDto};

pub fn format_topic_kind(k: TopicKind) -> &'static str {
    match k {
        TopicKind::Publish => "publish",
        TopicKind::Subscribe => "subscribe",
        TopicKind::RequestReply => "request_reply",
        TopicKind::Intercept => "intercept",
    }
}

pub fn format_auth_mode(m: RouteAuthMode) -> &'static str {
    match m {
        RouteAuthMode::Required => "required",
        RouteAuthMode::Optional => "optional",
        RouteAuthMode::Public => "public",
    }
}

pub fn format_renderer(r: PluginUiRenderer) -> &'static str {
    match r {
        PluginUiRenderer::ClientModule => "client_module",
        PluginUiRenderer::SandboxIframe => "sandbox_iframe",
        PluginUiRenderer::Declarative => "declarative",
    }
}

pub fn format_settings_scope(s: SettingsScope) -> &'static str {
    match s {
        SettingsScope::Global => "global",
        SettingsScope::Tenant => "tenant",
        SettingsScope::User => "user",
        SettingsScope::Workspace => "workspace",
    }
}

pub fn format_ui_slot(s: PluginUiSlotSpec) -> crate::contracts_plugins::UiSlotContributionDto {
    crate::contracts_plugins::UiSlotContributionDto {
        slot: s.slot,
        id: s.id,
        title: s.title,
        description: s.description,
        order: s.order,
        badge: s.badge,
        action_tab: s.action_view,
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientBootPluginDto {
    pub plugin_id: String,
    pub rev: String,
    #[ts(type = "Record<string, unknown>")]
    pub config: Value,
    pub entries: Vec<String>,
    pub external_imports: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientBootGraphDto {
    pub plugins: Vec<ClientBootPluginDto>,
}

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
