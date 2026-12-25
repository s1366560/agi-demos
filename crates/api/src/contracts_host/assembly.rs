//! Assembly wire projection for the current authenticated principal.
use agistack_plugins::{UiAssemblySettingsSection, UiAssemblySnapshot};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use super::{
    format_settings_scope, PluginUiViewDto, UiAssemblyCommandDto, UiAssemblySlotDto,
    UiAssemblyViewDto,
};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiHostAccessDto {
    pub can_inspect_plugins: bool,
    pub can_manage_plugins: bool,
    pub can_manage_grants: bool,
    pub can_admin_tenants: bool,
    pub can_create_tenants: bool,
    pub can_manage_users: bool,
    pub can_inspect_events: bool,
    pub can_publish_events: bool,
    pub can_inspect_routes: bool,
    pub can_manage_network_policy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiAssemblySettingsSectionDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub revision: Option<u64>,
    pub plugin_id: String,
    pub plugin_name: String,
    pub description: String,
    pub scope: String,
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "'settings' | 'plugin'")]
    pub placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub patch_fields: Option<Vec<String>>,
    #[ts(type = "Record<string, unknown> | null")]
    pub schema: Option<Value>,
    #[ts(type = "Record<string, unknown>")]
    pub ui_schema: Value,
    pub secret_fields: Vec<String>,
    #[ts(type = "Record<string, unknown>")]
    pub value: Value,
    pub settings_view: Option<PluginUiViewDto>,
    pub settings_asset_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub settings_module_url: Option<String>,
}

impl From<UiAssemblySettingsSection> for UiAssemblySettingsSectionDto {
    fn from(s: UiAssemblySettingsSection) -> Self {
        Self {
            revision: Some(s.revision),
            plugin_id: s.plugin_id,
            plugin_name: s.plugin_name,
            description: s.description,
            scope: format_settings_scope(s.scope).to_string(),
            category: s.category,
            placement: s.placement,
            patch_fields: s.patch_fields,
            schema: s.schema,
            ui_schema: s.ui_schema,
            secret_fields: s.secret_fields,
            value: s.value,
            settings_view: s.settings_view.map(Into::into),
            settings_asset_url: s.settings_asset_url,
            settings_module_url: s.settings_module_url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiNotificationPolicyDto {
    pub granted: bool,
    pub types: Vec<String>,
    pub actions: Vec<String>,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pending_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiAssemblyDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sandbox_plugins: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(
        optional,
        type = "Record<string, import('./UiNotificationPolicyDto').UiNotificationPolicyDto>"
    )]
    pub notification_policies: Option<std::collections::BTreeMap<String, UiNotificationPolicyDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub on_demand_views: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parallel_plugins: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_plugins: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host_access: Option<UiHostAccessDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, string>")]
    pub plugin_generations: Option<std::collections::BTreeMap<String, String>>,
    pub active_plugins: Vec<String>,
    pub views: Vec<UiAssemblyViewDto>,
    pub slots: Vec<UiAssemblySlotDto>,
    pub commands: Vec<UiAssemblyCommandDto>,
    pub settings_sections: Vec<UiAssemblySettingsSectionDto>,
}

impl From<UiAssemblySnapshot> for UiAssemblyDto {
    fn from(s: UiAssemblySnapshot) -> Self {
        Self {
            sandbox_plugins: Some(s.sandbox_plugins),
            notification_policies: Some(
                s.notification_policies
                    .into_iter()
                    .map(|(id, (granted, spec))| {
                        (
                            id,
                            UiNotificationPolicyDto {
                                granted,
                                types: spec.types,
                                actions: spec.actions,
                                reasons: spec.reasons,
                                pending_source: spec.pending_source,
                            },
                        )
                    })
                    .collect(),
            ),
            on_demand_views: (!s.on_demand_views.is_empty()).then_some(s.on_demand_views),
            host_access: None,
            parallel_plugins: None,
            session_plugins: None,
            plugin_generations: None,
            active_plugins: s.active_plugins,
            views: s.views.into_iter().map(Into::into).collect(),
            slots: s.slots.into_iter().map(Into::into).collect(),
            commands: s.commands.into_iter().map(Into::into).collect(),
            settings_sections: s.settings_sections.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiLeaseRequestDto {
    pub plugin_id: String,
    pub scope: String,
    pub entry: String,
    #[serde(default)]
    #[ts(optional)]
    pub expected_lease_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiLeaseDto {
    pub lease_id: String,
    pub plugin_id: String,
    pub scope: String,
    pub entry: String,
    pub generation: String,
    #[ts(type = "number")]
    pub expires_at_ms: u64,
    pub graph: super::ClientBootGraphDto,
    pub assembly: UiAssemblyDto,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiLeaseBatchRenewRequestDto {
    pub lease_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiLeaseBatchRenewItemDto {
    pub lease_id: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub lease: Option<UiLeaseDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UiLeaseBatchRenewResponseDto {
    pub results: Vec<UiLeaseBatchRenewItemDto>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_assemblies_omit_view_activation_hints_and_new_ones_keep_full_ids() {
        let mut snapshot = UiAssemblySnapshot::default();
        let old = serde_json::to_value(UiAssemblyDto::from(snapshot.clone())).unwrap();
        assert!(old.get("on_demand_views").is_none());
        let restored: UiAssemblyDto = serde_json::from_value(old).unwrap();
        assert!(restored.on_demand_views.is_none());
        snapshot
            .on_demand_views
            .push("example.audit:records".into());
        let wire = serde_json::to_value(UiAssemblyDto::from(snapshot)).unwrap();
        assert_eq!(
            wire["on_demand_views"],
            serde_json::json!(["example.audit:records"])
        );
    }
}
