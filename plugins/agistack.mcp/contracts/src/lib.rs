//! Public agistack.mcp contracts.
use serde::{Deserialize, Serialize};

pub const TOPIC_MCP_STATUS: &str = "mcp.server.status";
pub const TOPIC_MCP_CONNECT: &str = "mcp.server.connect";
pub const TOPIC_MCP_DISCONNECT: &str = "mcp.server.disconnect";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct McpCapabilitiesDto {
    pub can_manage: bool,
    pub transports: Vec<String>,
    pub execd_modes: Vec<String>,
}

fn default_execd_name() -> String {
    "execd".to_string()
}

fn default_local_mode() -> String {
    "local".to_string()
}

fn default_dot() -> String {
    ".".to_string()
}

fn default_stdio() -> String {
    "stdio".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct McpServerSummaryDto {
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub call_timeout_ms: u64,
    pub tool_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct AddMcpServerRequest {
    pub name: String,
    /// `"stdio" | "http" | "ws"`
    #[serde(default = "default_stdio")]
    pub transport: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub call_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ConnectExecdRequest {
    #[serde(default = "default_execd_name")]
    pub name: String,
    /// `"local" | "docker" | "ssh"`
    #[serde(default = "default_local_mode")]
    pub mode: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default = "default_dot")]
    pub workspace_root: String,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub call_timeout_ms: Option<u64>,
}
