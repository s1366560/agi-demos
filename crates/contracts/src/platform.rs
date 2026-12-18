//! Platform settings, capabilities and session responses.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SettingsNamespaceDto {
    pub namespace: String,
    pub title: String,
    pub description: String,
    #[ts(type = "Record<string, unknown>")]
    pub json_schema: Value,
    #[ts(type = "Record<string, unknown>")]
    pub current_value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct DistillSessionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub index_failures: Option<usize>,
    pub session_id: String,
    pub memories_saved: usize,
    pub graph_edges_upserted: usize,
    pub skipped: bool,
    pub rationale: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CapabilitiesStatusDto {
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
    pub lsp_command: Option<String>,
    pub detected_languages: Vec<String>,
    pub docker_available: bool,
    pub sandbox_backend: String,
    pub browser_mounted: bool,
    pub cua_mounted: bool,
    pub vector_index_enabled: bool,
    pub dynamic_providers: Vec<String>,
}
