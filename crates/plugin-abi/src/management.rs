//! Topics served by the permission-gated plugin manager.
pub const TOPIC_HOST_PLUGINS_MANAGE: &str = "host.plugins.manage";
pub const TOPIC_HOST_PLUGINS_MARKET: &str = "host.plugins.market";
pub const TOPIC_HOST_PLUGINS_RUNTIME_INSPECT: &str = "host.plugins.runtime_inspect";

/// Correlates declarative MCP acquisition, health checks and disposal. A later
/// activation of the same package must never release an earlier instance.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct McpSidecarRequest {
    pub plugin_id: String,
    pub instance_id: String,
    pub name: String,
    /// Only the initial acquisition for a replacement may share a live lease.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replacing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
}
