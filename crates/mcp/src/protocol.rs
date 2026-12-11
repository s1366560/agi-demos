//! MCP JSON-RPC 2.0 transport configurations, tool descriptors, and errors.

use std::collections::BTreeMap;

use agistack_core::tool_definition::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP transport disconnected: {0}")]
    Disconnected(String),
    #[error("{0}")]
    SsrfDenied(String),
    #[error("MCP secret store error: {0}")]
    SecretStore(String),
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

#[derive(Clone, Serialize, Deserialize)]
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

impl std::fmt::Debug for McpTransportConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let redacted_env: BTreeMap<&str, &str> =
                    env.keys().map(|k| (k.as_str(), "[REDACTED]")).collect();
                f.debug_struct("Stdio")
                    .field("command", command)
                    .field("args", args)
                    .field("env", &redacted_env)
                    .field("cwd", cwd)
                    .finish()
            }
            Self::StreamableHttp {
                url,
                bearer_token,
                headers,
            } => {
                let redacted_token = bearer_token.as_ref().map(|_| "[REDACTED]");
                let redacted_headers: BTreeMap<&str, &str> =
                    headers.keys().map(|k| (k.as_str(), "[REDACTED]")).collect();
                f.debug_struct("StreamableHttp")
                    .field("url", url)
                    .field("bearer_token", &redacted_token)
                    .field("headers", &redacted_headers)
                    .finish()
            }
            Self::WebSocket { url, bearer_token } => {
                let redacted_token = bearer_token.as_ref().map(|_| "[REDACTED]");
                f.debug_struct("WebSocket")
                    .field("url", url)
                    .field("bearer_token", &redacted_token)
                    .finish()
            }
        }
    }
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

impl McpServerConfig {
    /// Return a copy with all secret material (`bearer_token`, `env`, `headers`) stripped.
    pub fn redacted(&self) -> Self {
        let transport = match &self.transport {
            McpTransportConfig::Stdio {
                command, args, cwd, ..
            } => McpTransportConfig::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: BTreeMap::new(),
                cwd: cwd.clone(),
            },
            McpTransportConfig::StreamableHttp { url, .. } => McpTransportConfig::StreamableHttp {
                url: url.clone(),
                bearer_token: None,
                headers: BTreeMap::new(),
            },
            McpTransportConfig::WebSocket { url, .. } => McpTransportConfig::WebSocket {
                url: url.clone(),
                bearer_token: None,
            },
        };
        Self {
            name: self.name.clone(),
            transport,
            call_timeout_ms: self.call_timeout_ms,
            enabled: self.enabled,
        }
    }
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
