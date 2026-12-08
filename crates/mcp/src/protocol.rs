//! MCP JSON-RPC 2.0 transport configurations, tool descriptors, and errors.

use std::collections::BTreeMap;

use memstack_core::tool_definition::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP transport disconnected: {0}")]
    Disconnected(String),
    #[error("MCP request timed out after {0}ms")]
    TimedOut(u64),
    #[error("MCP protocol error ({code}): {message}")]
    Rpc { code: i64, message: String },
    #[error("MCP server '{0}' not found")]
    UnknownServer(String),
    #[error("MCP HTTP error {status}: {body}")]
    Http { status: u16, body: String },
    #[error("MCP JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("MCP I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        bearer_token: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    WebSocket {
        url: String,
        #[serde(default)]
        bearer_token: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransportConfig,
    #[serde(default = "default_call_timeout_ms")]
    pub call_timeout_ms: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_call_timeout_ms() -> u64 {
    30_000
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
}

impl McpToolInfo {
    pub fn namespaced_name(&self, server: &str) -> String {
        format!("mcp__{server}__{}", self.name)
    }

    pub fn to_tool_definition(&self, server: &str) -> ToolDefinition {
        let schema = if self.input_schema.is_object() {
            self.input_schema.clone()
        } else {
            json!({ "type": "object", "properties": {} })
        };
        ToolDefinition::new(
            self.namespaced_name(server),
            self.description
                .clone()
                .unwrap_or_else(|| format!("MCP tool {} from server {server}", self.name)),
            schema,
        )
    }
}

pub fn parse_namespaced_tool(full_name: &str) -> Option<(&str, &str)> {
    let rest = full_name.strip_prefix("mcp__")?;
    rest.split_once("__")
}

pub fn parse_rpc_result(msg: &Value) -> Result<Value, McpError> {
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error")
            .to_string();
        return Err(McpError::Rpc { code, message });
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}
