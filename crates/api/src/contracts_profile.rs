//! Versioned management contracts. Keep credentials out of Debug and error text.
use agistack_plugins::manager::{PluginRowChange, PluginRowOp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

#[derive(Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub enum ProfileRowOperation {
    Patch,
    Insert,
    Remove,
}

#[derive(Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ProfileRowChange {
    pub row_id: String,
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<ProfileRowOperation>,
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[ts(optional, type = "Record<string, unknown>")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Map<String, Value>>,
    #[ts(optional, type = "number")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[ts(optional)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_permissions: Option<Vec<String>>,
}

impl From<ProfileRowChange> for PluginRowChange {
    fn from(row: ProfileRowChange) -> Self {
        Self {
            row_id: row.row_id,
            op: match row.op.unwrap_or(ProfileRowOperation::Patch) {
                ProfileRowOperation::Patch => PluginRowOp::Patch,
                ProfileRowOperation::Insert => PluginRowOp::Insert,
                ProfileRowOperation::Remove => PluginRowOp::Remove,
            },
            plugin_id: row.plugin_id,
            enabled: row.enabled,
            config: row.config.map(Value::Object),
            expected_revision: row.expected_revision,
            granted_permissions: row.granted_permissions,
        }
    }
}

#[derive(Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PluginProfilePatchRequest {
    #[ts(type = "number")]
    pub expected_patch_revision: u64,
    pub changes: Vec<ProfileRowChange>,
}
