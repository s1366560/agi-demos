//! Plugin management requests and responses. Preserve the original public
//! imports for UI assembly types.
use agistack_runtime::{
    DeclaredPermission, FiberState, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
    PluginUiCommandSpec, PluginUiSlotSpec, PluginUiViewSpec, SettingsScope,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

use crate::manifest::CompatibilityReport;
pub use crate::ui::{
    UiAssemblyCommand, UiAssemblySettingsSection, UiAssemblySlot, UiAssemblySnapshot,
    UiAssemblyView,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginReleaseView {
    pub revision: u64,
    pub artifact: String,
    pub previous_artifact: Option<String>,
    pub unavailable_optional: Vec<String>,
}

/// Aggregate worker activity for one currently published plugin row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginExecutionView {
    pub state: String,
    pub start_count: u64,
    pub last_start_reason: Option<String>,
    pub last_start_ms: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledPluginView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<PluginReleaseView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<PluginExecutionView>,
    pub plugin_id: Option<String>,
    pub multi_instance: bool,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: PluginRuntimeKind,
    /// `"packaged"`, `"market"`, or `"local"`.
    pub source: String,
    pub state: FiberState,
    pub enabled: bool,
    pub listed_by_default: bool,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub dependents: Vec<String>,
    pub tools: Vec<String>,
    pub permissions_required: Vec<String>,
    #[serde(default)]
    pub permissions_optional: Vec<String>,
    pub permissions_granted: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermission>,
    pub routes: Vec<PluginRouteSpec>,
    pub ui_views: Vec<PluginUiViewSpec>,
    pub ui_slots: Vec<PluginUiSlotSpec>,
    pub ui_commands: Vec<PluginUiCommandSpec>,
    pub settings_scope: SettingsScope,
    #[serde(default)]
    pub has_settings_view: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<Value>,
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    pub config: Value,
    pub config_revision: u64,
    pub compatibility: CompatibilityReport,
    pub can_uninstall: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInspectResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_review: Option<PluginUpdateReviewDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_document_migration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_module_migration: Option<String>,
    #[serde(default)]
    pub package_sha256: Option<String>,
    #[serde(default)]
    pub signer_key_id: Option<String>,
    #[serde(default)]
    pub requires_publisher_trust: bool,
    #[serde(default)]
    pub trusted: bool,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: PluginRuntimeKind,
    pub author: Option<String>,
    pub category: String,
    pub engine_range: Option<String>,
    pub platforms: Vec<String>,
    pub provides: Vec<String>,
    pub dependencies: Vec<String>,
    pub permissions_required: Vec<String>,
    #[serde(default)]
    pub permissions_optional: Vec<String>,
    pub declared_permissions: Vec<DeclaredPermission>,
    pub declared_tools: Vec<String>,
    pub declared_routes: Vec<PluginRouteSpec>,
    pub declared_ui_views: Vec<PluginUiViewSpec>,
    pub declared_ui_slots: Vec<PluginUiSlotSpec>,
    pub has_skills: bool,
    pub has_workflows: bool,
    pub has_rules: bool,
    pub has_ui_assets: bool,
    pub entries_valid: bool,
    pub entry_error: Option<String>,
    pub compatibility: CompatibilityReport,
    pub installed: bool,
    pub installed_version: Option<String>,
    #[serde(default)]
    pub added_permissions: Vec<String>,
    #[serde(default)]
    pub removed_permissions: Vec<String>,
    pub readme_markdown: Option<String>,
    pub config_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInstallRequest {
    pub spec: String,
    #[serde(default)]
    pub allow_incompatible: bool,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default)]
    pub risk_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUpdateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub allow_incompatible: bool,
    #[serde(default)]
    pub accept_risk: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_reason: Option<String>,
    #[serde(default)]
    pub allow_downgrade: bool,
    #[serde(default)]
    pub force: bool,
}

/// Exact signed release and the required capabilities absent from the installed grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
#[serde(deny_unknown_fields)]
pub struct PluginUpdateReviewDto {
    pub plugin_id: String,
    pub current_version: String,
    pub target_version: String,
    pub previous_signer_key_id: String,
    pub signer_key_id: String,
    pub expected_sha256: String,
    pub missing_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub permissions_optional: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub notification_granted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub allow_notifications: Option<bool>,
    pub review_token: String,
}

impl PluginUpdateReviewDto {
    pub fn requires_consent(&self) -> bool {
        self.allow_notifications.is_some()
            || !self.missing_permissions.is_empty()
            || self.signer_key_id != self.previous_signer_key_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUpdateCandidate {
    pub plugin_id: String,
    pub name: String,
    pub current_version: String,
    pub latest_version: String,
    pub index_id: String,
    pub source: String,
    pub is_major_update: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_key_id: Option<String>,
    pub signer_matches_installed: bool,
    pub compatibility: CompatibilityReport,
    #[serde(default)]
    pub available_versions: Vec<String>,
    #[serde(default)]
    pub requires_client_upgrade: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_contracts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginToggleResult {
    pub plugin_id: String,
    pub enabled: bool,
    pub state: FiberState,
    pub needs_restart: bool,
    pub needs_reload: bool,
    pub affected_plugins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginConfigUpdateResult {
    pub plugin_id: String,
    pub applied: bool,
    pub config: Value,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPermissionsUpdateResult {
    pub plugin_id: String,
    pub granted_permissions: Vec<String>,
    pub reloaded: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct InstalledPackageState {
    pub(crate) package_binding: Option<String>,
    pub(crate) client_assets: Option<std::sync::Arc<crate::ui::ClientAssetIndex>>,
    pub(crate) dir: PathBuf,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) source: String,
    pub(crate) readme: Option<String>,
}
