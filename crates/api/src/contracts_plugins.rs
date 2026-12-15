//! Zero-privilege Plugin Hub & Lifecycle wire contracts exported via `ts-rs`
//! to `apps/web/src/generated/`.

use agistack_plugins::{
    CompatibilityExemption, CompatibilityReport, CompatibilityState, IndexHealthCheck,
    InstalledPluginView, MarketIndexConfig, MarketIndexKind, MarketPluginSummary,
    MarketSearchResponse, MarketVersionEntry, PendingRestartItem, PluginConfigUpdateResult,
    PluginDiagnosticsReport, PluginInspectResult, PluginInstallRequest, PluginLogEntry,
    PluginTaskKind, PluginTaskSnapshot, PluginTaskStatus, PluginToggleResult,
};
use agistack_runtime::{DeclaredPermission, FiberState, PluginRuntimeKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::contracts_host::{
    format_settings_scope, format_ui_slot, PluginRouteSpecDto, PluginUiCommandDto, PluginUiViewDto,
};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct UiSlotContributionDto {
    pub slot: String,
    pub id: String,
    pub title: String,
    pub description: String,
    pub order: i32,
    pub badge: Option<String>,
    pub action_tab: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DeclaredPermissionDto {
    pub id: String,
    pub description: String,
    pub default_roles: Vec<String>,
}

impl From<DeclaredPermission> for DeclaredPermissionDto {
    fn from(d: DeclaredPermission) -> Self {
        Self {
            id: d.id,
            description: d.description,
            default_roles: d.default_roles,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CompatibilityReportDto {
    pub state: String,
    pub host_api_version: String,
    pub required_engine: Option<String>,
    pub current_platform: String,
    pub reason: Option<String>,
}

impl From<CompatibilityReport> for CompatibilityReportDto {
    fn from(r: CompatibilityReport) -> Self {
        Self {
            state: format_compat_state(r.state).to_string(),
            host_api_version: r.host_api_version,
            required_engine: r.required_engine,
            current_platform: r.current_platform,
            reason: r.reason,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct InstalledPluginDto {
    // Absent on the package's default row, whose ID equals the plugin ID.
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_instance: Option<bool>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: String,
    pub source: String,
    pub state: String,
    pub enabled: bool,
    pub listed_by_default: bool,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub dependents: Vec<String>,
    pub tools: Vec<String>,
    pub permissions_required: Vec<String>,
    pub permissions_granted: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermissionDto>,
    pub routes: Vec<PluginRouteSpecDto>,
    pub ui_views: Vec<PluginUiViewDto>,
    pub ui_slots: Vec<UiSlotContributionDto>,
    pub ui_commands: Vec<PluginUiCommandDto>,
    pub settings_scope: String,
    #[ts(type = "Record<string, unknown> | null")]
    pub config_schema: Option<Value>,
    #[ts(type = "Record<string, unknown>")]
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    #[ts(type = "Record<string, unknown>")]
    pub config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub config_revision: Option<u64>,
    pub compatibility: CompatibilityReportDto,
    pub can_uninstall: bool,
    pub last_error: Option<String>,
}

impl From<InstalledPluginView> for InstalledPluginDto {
    fn from(v: InstalledPluginView) -> Self {
        Self {
            plugin_id: v.plugin_id,
            multi_instance: v.multi_instance.then_some(true),
            id: v.id,
            name: v.name,
            version: v.version,
            description: v.description,
            kind: format_plugin_kind(v.kind).to_string(),
            source: v.source,
            state: format_fiber_state(v.state).to_string(),
            enabled: v.enabled,
            listed_by_default: v.listed_by_default,
            provides: v.provides,
            dependencies: v.dependencies,
            dependents: v.dependents,
            tools: v.tools,
            permissions_required: v.permissions_required,
            permissions_granted: v.permissions_granted,
            declared_permissions: v.declared_permissions.into_iter().map(Into::into).collect(),
            routes: v.routes.into_iter().map(Into::into).collect(),
            ui_views: v.ui_views.into_iter().map(Into::into).collect(),
            ui_slots: v.ui_slots.into_iter().map(format_ui_slot).collect(),
            ui_commands: v.ui_commands.into_iter().map(Into::into).collect(),
            settings_scope: format_settings_scope(v.settings_scope).to_string(),
            config_schema: v.config_schema,
            ui_schema: v.ui_schema,
            secret_fields: v.secret_fields,
            config: v.config,
            config_revision: Some(v.config_revision),
            compatibility: v.compatibility.into(),
            can_uninstall: v.can_uninstall,
            last_error: v.last_error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginInspectRequest {
    pub spec: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginInspectDto {
    pub package_sha256: Option<String>,
    pub signer_key_id: Option<String>,
    pub trusted: bool,
    pub requires_publisher_trust: bool,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: String,
    pub author: Option<String>,
    pub category: String,
    pub engine_range: Option<String>,
    pub platforms: Vec<String>,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub permissions_required: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermissionDto>,
    pub declared_tools: Vec<String>,
    pub declared_routes: Vec<PluginRouteSpecDto>,
    pub declared_ui_views: Vec<PluginUiViewDto>,
    pub declared_ui_slots: Vec<UiSlotContributionDto>,
    pub has_skills: bool,
    pub has_workflows: bool,
    pub has_rules: bool,
    pub has_ui_assets: bool,
    pub entries_valid: bool,
    pub entry_error: Option<String>,
    pub compatibility: CompatibilityReportDto,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub readme_markdown: Option<String>,
    #[ts(type = "Record<string, unknown> | null")]
    pub config_schema: Option<Value>,
}

impl From<PluginInspectResult> for PluginInspectDto {
    fn from(r: PluginInspectResult) -> Self {
        Self {
            package_sha256: r.package_sha256,
            signer_key_id: r.signer_key_id,
            trusted: r.trusted,
            requires_publisher_trust: r.requires_publisher_trust,
            id: r.id,
            name: r.name,
            version: r.version,
            description: r.description,
            kind: format_plugin_kind(r.kind).to_string(),
            author: r.author,
            category: r.category,
            engine_range: r.engine_range,
            platforms: r.platforms,
            provides: r.provides,
            dependencies: r.dependencies,
            permissions_required: r.permissions_required,
            declared_permissions: r.declared_permissions.into_iter().map(Into::into).collect(),
            declared_tools: r.declared_tools,
            declared_routes: r.declared_routes.into_iter().map(Into::into).collect(),
            declared_ui_views: r.declared_ui_views.into_iter().map(Into::into).collect(),
            declared_ui_slots: r
                .declared_ui_slots
                .into_iter()
                .map(format_ui_slot)
                .collect(),
            has_skills: r.has_skills,
            has_workflows: r.has_workflows,
            has_rules: r.has_rules,
            has_ui_assets: r.has_ui_assets,
            entries_valid: r.entries_valid,
            entry_error: r.entry_error,
            compatibility: r.compatibility.into(),
            installed: r.installed,
            installed_version: r.installed_version,
            readme_markdown: r.readme_markdown,
            config_schema: r.config_schema,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginRowInsertRequest {
    pub plugin_id: String,
    pub row_id: String,
    #[ts(type = "number")]
    pub expected_patch_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginRowRemoveQuery {
    #[ts(type = "number")]
    pub expected_patch_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginRowToggle {
    pub row_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginBatchToggleRequest {
    #[ts(type = "number")]
    pub expected_patch_revision: u64,
    pub changes: Vec<PluginRowToggle>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginPatchRevision {
    #[ts(type = "number")]
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginToggleRequest {
    pub enabled: bool,
    #[serde(default)]
    pub cascade: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub expected_patch_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginToggleResponse {
    pub plugin_id: String,
    pub enabled: bool,
    pub state: String,
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub affected_plugins: Vec<String>,
}

impl From<PluginToggleResult> for PluginToggleResponse {
    fn from(r: PluginToggleResult) -> Self {
        Self {
            plugin_id: r.plugin_id,
            enabled: r.enabled,
            state: format_fiber_state(r.state).to_string(),
            needs_restart: r.needs_restart,
            needs_reload: r.needs_reload,
            affected_plugins: r.affected_plugins,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginConfigUpdateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub expected_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub expected_patch_revision: Option<u64>,
    #[ts(type = "Record<string, unknown>")]
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginConfigUpdateResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub applied: Option<bool>,
    pub plugin_id: String,
    #[ts(type = "Record<string, unknown>")]
    pub config: Value,
    #[ts(type = "number")]
    pub revision: u64,
}

impl From<PluginConfigUpdateResult> for PluginConfigUpdateResponse {
    fn from(r: PluginConfigUpdateResult) -> Self {
        Self {
            applied: Some(r.applied),
            plugin_id: r.plugin_id,
            config: r.config,
            revision: r.revision,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginInstallRequestDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_sha256: Option<String>,
    pub spec: String,
    #[serde(default)]
    pub allow_incompatible: bool,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default)]
    pub risk_reason: Option<String>,
}

impl From<PluginInstallRequestDto> for PluginInstallRequest {
    fn from(r: PluginInstallRequestDto) -> Self {
        Self {
            spec: r.spec,
            allow_incompatible: r.allow_incompatible,
            accept_risk: r.accept_risk,
            risk_reason: r.risk_reason,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginTaskDto {
    pub id: String,
    pub kind: String,
    pub plugin_id: String,
    pub spec: String,
    pub status: String,
    pub progress: u8,
    pub stage: String,
    pub lines: Vec<String>,
    pub error: Option<String>,
    pub needs_restart: bool,
    pub needs_reload: bool,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number | null")]
    pub started_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub finished_at_ms: Option<i64>,
}

impl From<PluginTaskSnapshot> for PluginTaskDto {
    fn from(t: PluginTaskSnapshot) -> Self {
        Self {
            id: t.id,
            kind: format_task_kind(t.kind).to_string(),
            plugin_id: t.plugin_id,
            spec: t.spec,
            status: format_task_status(t.status).to_string(),
            progress: t.progress,
            stage: t.stage,
            lines: t.lines,
            error: t.error,
            needs_restart: t.needs_restart,
            needs_reload: t.needs_reload,
            created_at_ms: t.created_at_ms,
            started_at_ms: t.started_at_ms,
            finished_at_ms: t.finished_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MarketIndexConfigDto {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: String,
    pub enabled: bool,
    pub priority: i32,
}

impl From<MarketIndexConfig> for MarketIndexConfigDto {
    fn from(c: MarketIndexConfig) -> Self {
        Self {
            id: c.id,
            name: c.name,
            url: c.url,
            kind: format_index_kind(c.kind).to_string(),
            enabled: c.enabled,
            priority: c.priority,
        }
    }
}

impl TryFrom<MarketIndexConfigDto> for MarketIndexConfig {
    type Error = String;
    fn try_from(d: MarketIndexConfigDto) -> Result<Self, Self::Error> {
        let kind = match d.kind.as_str() {
            "builtin" => MarketIndexKind::Builtin,
            "dsh_v1" => MarketIndexKind::DshV1,
            "dsh_hub_api" => MarketIndexKind::DshHubApi,
            other => return Err(format!("invalid market index kind '{other}'")),
        };
        Ok(Self {
            id: d.id,
            name: d.name,
            url: d.url,
            kind,
            enabled: d.enabled,
            priority: d.priority,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MarketVersionDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub signer_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sha256: Option<String>,
    pub version: String,
    pub engine_range: Option<String>,
    pub published_at: Option<String>,
    pub download_url: Option<String>,
}

impl From<MarketVersionEntry> for MarketVersionDto {
    fn from(v: MarketVersionEntry) -> Self {
        Self {
            signer_key_id: v.signer_key_id,
            sha256: v.sha256,
            version: v.version,
            engine_range: v.engine_range,
            published_at: v.published_at,
            download_url: v.download_url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MarketPluginSummaryDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, Record<string, unknown>>")]
    pub locales: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub category: String,
    pub kind: String,
    pub keywords: Vec<String>,
    pub index_id: String,
    pub engine_range: Option<String>,
    pub platforms: Vec<String>,
    #[ts(type = "number")]
    pub stars: u64,
    #[ts(type = "number")]
    pub forks: u64,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub icon_url: Option<String>,
    pub updated_at: Option<String>,
    pub versions: Vec<MarketVersionDto>,
    pub install_spec: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub update_available: bool,
    pub compatibility: Option<CompatibilityReportDto>,
}

impl From<MarketPluginSummary> for MarketPluginSummaryDto {
    fn from(s: MarketPluginSummary) -> Self {
        Self {
            locales: (!s.locales.is_empty()).then_some(s.locales),
            id: s.id,
            name: s.name,
            version: s.version,
            description: s.description,
            author: s.author,
            category: s.category,
            kind: format_plugin_kind(s.kind).to_string(),
            keywords: s.keywords,
            index_id: s.index_id,
            engine_range: s.engine_range,
            platforms: s.platforms,
            stars: s.stars,
            forks: s.forks,
            homepage: s.homepage,
            repository: s.repository,
            icon_url: s.icon_url,
            updated_at: s.updated_at,
            versions: s.versions.into_iter().map(Into::into).collect(),
            install_spec: s.install_spec,
            installed: s.installed,
            installed_version: s.installed_version,
            update_available: s.update_available,
            compatibility: s.compatibility.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MarketSearchResponseDto {
    pub items: Vec<MarketPluginSummaryDto>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub categories: Vec<String>,
    pub warnings: Vec<String>,
}

impl From<MarketSearchResponse> for MarketSearchResponseDto {
    fn from(r: MarketSearchResponse) -> Self {
        Self {
            items: r.items.into_iter().map(Into::into).collect(),
            total: r.total,
            page: r.page,
            page_size: r.page_size,
            categories: r.categories,
            warnings: r.warnings,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CompatibilityExemptionDto {
    pub plugin_id: String,
    pub allowed_version: String,
    pub host_api_version: String,
    pub reason: String,
    #[ts(type = "number")]
    pub granted_at_ms: i64,
}

impl From<CompatibilityExemption> for CompatibilityExemptionDto {
    fn from(e: CompatibilityExemption) -> Self {
        Self {
            plugin_id: e.plugin_id,
            allowed_version: e.allowed_version,
            host_api_version: e.host_api_version,
            reason: e.reason,
            granted_at_ms: e.granted_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SetExemptionRequest {
    pub plugin_id: String,
    pub allowed_version: String,
    pub accept_risk: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginLogEntryDto {
    #[ts(type = "number")]
    pub timestamp_ms: i64,
    pub level: String,
    pub category: String,
    pub plugin_id: Option<String>,
    pub task_id: Option<String>,
    pub message: String,
    #[ts(type = "Record<string, unknown>")]
    pub details: Value,
}

impl From<PluginLogEntry> for PluginLogEntryDto {
    fn from(e: PluginLogEntry) -> Self {
        Self {
            timestamp_ms: e.timestamp_ms,
            level: e.level,
            category: e.category,
            plugin_id: e.plugin_id,
            task_id: e.task_id,
            message: e.message,
            details: e.details,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PendingRestartItemDto {
    pub plugin_id: String,
    pub reason: String,
    pub needs_restart: bool,
    pub needs_reload: bool,
    #[ts(type = "number")]
    pub recorded_at_ms: i64,
}

impl From<PendingRestartItem> for PendingRestartItemDto {
    fn from(p: PendingRestartItem) -> Self {
        Self {
            plugin_id: p.plugin_id,
            reason: p.reason,
            needs_restart: p.needs_restart,
            needs_reload: p.needs_reload,
            recorded_at_ms: p.recorded_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct IndexHealthCheckDto {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub ok: bool,
    pub message: String,
}

impl From<IndexHealthCheck> for IndexHealthCheckDto {
    fn from(h: IndexHealthCheck) -> Self {
        Self {
            id: h.id,
            name: h.name,
            url: h.url,
            enabled: h.enabled,
            ok: h.ok,
            message: h.message,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginDiagnosticsDto {
    pub host_api_version: String,
    pub platform: String,
    pub profile: String,
    pub profile_dir: String,
    pub profile_dir_writable: bool,
    pub wasm_ptc_ready: bool,
    pub active_fibers_count: usize,
    pub active_capabilities_count: usize,
    pub installed_packages_count: usize,
    pub enabled_indexes_count: usize,
    pub pending_restarts: Vec<PendingRestartItemDto>,
    pub index_checks: Vec<IndexHealthCheckDto>,
}

impl From<PluginDiagnosticsReport> for PluginDiagnosticsDto {
    fn from(r: PluginDiagnosticsReport) -> Self {
        Self {
            host_api_version: r.host_api_version,
            platform: r.platform,
            profile: r.profile,
            profile_dir: r.profile_dir,
            profile_dir_writable: r.profile_dir_writable,
            wasm_ptc_ready: r.wasm_ptc_ready,
            active_fibers_count: r.active_fibers_count,
            active_capabilities_count: r.active_capabilities_count,
            installed_packages_count: r.installed_packages_count,
            enabled_indexes_count: r.enabled_indexes_count,
            pending_restarts: r.pending_restarts.into_iter().map(Into::into).collect(),
            index_checks: r.index_checks.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PluginOverviewDto {
    pub plugins: Vec<InstalledPluginDto>,
    pub tasks: Vec<PluginTaskDto>,
    pub pending_restarts: Vec<PendingRestartItemDto>,
    pub active_ui_slots: Vec<UiSlotContributionDto>,
    pub dependency_edges: Vec<[String; 2]>,
}

fn format_plugin_kind(k: PluginRuntimeKind) -> &'static str {
    k.as_str()
}

fn format_fiber_state(s: FiberState) -> &'static str {
    match s {
        FiberState::Pending => "pending",
        FiberState::Loading => "loading",
        FiberState::Active => "active",
        FiberState::Failed => "failed",
        FiberState::Unloading => "unloading",
        FiberState::Disposed => "disposed",
    }
}

fn format_compat_state(s: CompatibilityState) -> &'static str {
    match s {
        CompatibilityState::Compatible => "compatible",
        CompatibilityState::Exempted => "exempted",
        CompatibilityState::Incompatible => "incompatible",
    }
}

fn format_task_kind(k: PluginTaskKind) -> &'static str {
    match k {
        PluginTaskKind::Install => "install",
        PluginTaskKind::Update => "update",
        PluginTaskKind::Uninstall => "uninstall",
    }
}

fn format_task_status(s: PluginTaskStatus) -> &'static str {
    match s {
        PluginTaskStatus::Pending => "pending",
        PluginTaskStatus::Running => "running",
        PluginTaskStatus::Done => "done",
        PluginTaskStatus::Failed => "failed",
        PluginTaskStatus::Cancelled => "cancelled",
    }
}

fn format_index_kind(k: MarketIndexKind) -> &'static str {
    match k {
        MarketIndexKind::Builtin => "builtin",
        MarketIndexKind::DshV1 => "dsh_v1",
        MarketIndexKind::DshHubApi => "dsh_hub_api",
    }
}
