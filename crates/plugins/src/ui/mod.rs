//! UI metadata and assembly for active rows.
mod assembly;
mod imports;
mod lease_backend;
mod leases;
mod modules;
use agistack_runtime::{PluginUiCommandSpec, PluginUiSlotSpec, PluginUiViewSpec, SettingsScope};
pub use assembly::{PluginAssetResponse, PERM_UI_CLIENT_MODULE};
pub use lease_backend::{UiLeaseBackend, UiLeaseTxnFn};
pub(crate) use leases::UiLeases;
pub use leases::{
    ResolvedUiLeaseTarget, UiLeaseError, UiLeaseOwner, UiLeaseReclaimReport, UiLeaseRequest,
    UiLeaseSnapshot, MAX_LEASES_PER_TENANT,
};
pub(crate) use modules::ClientAssetIndex;
pub use modules::ClientModules;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAssemblyView {
    pub plugin_id: String,
    pub plugin_name: String,
    pub full_view_id: String,
    pub view: PluginUiViewSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAssemblySlot {
    pub plugin_id: String,
    pub slot: PluginUiSlotSpec,
    #[serde(default)]
    pub module_url: Option<String>,
    #[serde(default)]
    pub asset_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiAssemblyCommand {
    pub plugin_id: String,
    pub command: PluginUiCommandSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAssemblySettingsSection {
    pub plugin_id: String,
    pub revision: u64,
    pub plugin_name: String,
    pub description: String,
    pub scope: SettingsScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_view: Option<PluginUiViewSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_asset_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_module_url: Option<String>,
}

/// Authoritative UI assembly payload aggregated by the Host from all active plugins.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UiAssemblySnapshot {
    #[serde(default)]
    pub sandbox_plugins: Vec<String>,
    #[serde(default)]
    pub notification_policies: std::collections::BTreeMap<
        String,
        (bool, agistack_runtime::manifest::PluginNotificationSpec),
    >,
    pub active_plugins: Vec<String>,
    /// Fully qualified client views whose page leases start on first navigation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on_demand_views: Vec<String>,
    pub views: Vec<UiAssemblyView>,
    pub slots: Vec<UiAssemblySlot>,
    pub commands: Vec<UiAssemblyCommand>,
    pub settings_sections: Vec<UiAssemblySettingsSection>,
}
