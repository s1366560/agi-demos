//! MCP JSON-RPC 2.0 transport configurations, tool descriptors, and errors.

use std::collections::BTreeMap;

use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::agent::types::MediaAttachment;
use agistack_core::ports::{CoreError, CoreResult, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Maximum inline base64 payload size (16 MiB) accepted for MCP `image` and
/// `resource.blob` attachments before dropping to prevent session/memory bloat.
pub const MAX_MCP_INLINE_MEDIA_BASE64_BYTES: usize = 16 * 1024 * 1024;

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

/// MCP 2025-03-26 tool annotations emitted in `tools/list` (`tools[].annotations`).
/// Unknown future fields are intentionally ignored for forward compatibility.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolAnnotations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
}

/// Fail-closed risk derivation from optional MCP `annotations`.
///
/// Truth table:
/// - `None` -> `{ read_only: false, mutating: true, elevated: true }` (fail-closed)
/// - `readOnlyHint: true, destructiveHint: false | None` -> `{ read_only: true, mutating: false, elevated: false }`
/// - `readOnlyHint: true, destructiveHint: true` (contradictory) -> `{ read_only: false, mutating: true, elevated: true }`
/// - `readOnlyHint: false | None, destructiveHint: true | None` -> `{ read_only: false, mutating: true, elevated: true }`
/// - `readOnlyHint: false | None, destructiveHint: false` -> `{ read_only: false, mutating: true, elevated: false }`
pub fn derive_mcp_risk(annotations: Option<&McpToolAnnotations>) -> ToolRiskMetadata {
    let Some(ann) = annotations else {
        return ToolRiskMetadata::fail_closed();
    };
    let read_only = ann.read_only_hint == Some(true) && ann.destructive_hint != Some(true);
    let mutating = !read_only;
    let elevated = ann.destructive_hint.unwrap_or(!read_only);
    ToolRiskMetadata {
        read_only,
        mutating,
        elevated,
        host_consent_surface: false,
    }
}

impl McpToolInfo {
    pub fn namespaced_name(&self, server: &str) -> String {
        format!("mcp__{server}__{}", self.name)
    }

    pub fn risk_metadata(&self) -> ToolRiskMetadata {
        derive_mcp_risk(self.annotations.as_ref())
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

/// Parse an MCP `tools/call` JSON result into a structured [`ToolResult`],
/// surfacing `isError: true` as `CoreError::Tool` and converting `image` and
/// image `resource` blocks into [`MediaAttachment`] items without bloating text output.
pub fn parse_mcp_call_result(result: &Value) -> CoreResult<ToolResult> {
    let (parts, media) = parse_mcp_call_parts(result)?;
    Ok(ToolResult {
        output_json: parts.join("\n"),
        media,
        control_outcome: None,
        control_generation: None,
        permission_required: None,
    })
}

/// Keep text and text resources in wire order for a signed formatting policy.
/// Media stays on the host and retains the same limits as the native parser.
pub fn parse_mcp_call_parts(result: &Value) -> CoreResult<(Vec<String>, Vec<MediaAttachment>)> {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut text_parts: Vec<String> = Vec::new();
    let mut media: Vec<MediaAttachment> = Vec::new();
    let mut dropped_oversized_media: usize = 0;
    let mut skipped_non_image_blob = false;

    if let Some(items) = result.get("content").and_then(Value::as_array) {
        for item in items {
            let Some(kind) = item.get("type").and_then(Value::as_str) else {
                continue;
            };
            match kind {
                "text" => {
                    if let Some(txt) = item.get("text").and_then(Value::as_str) {
                        text_parts.push(txt.to_string());
                    }
                }
                "image" => {
                    let data = item
                        .get("data")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(data) = data {
                        let mime_type = item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("image/png");
                        if !mime_type.starts_with("image/")
                            || (data.starts_with("data:") && !data.starts_with("data:image/"))
                        {
                            skipped_non_image_blob = true;
                            continue;
                        }
                        if data.len() > MAX_MCP_INLINE_MEDIA_BASE64_BYTES {
                            dropped_oversized_media += 1;
                            tracing::warn!(
                                bytes = data.len(),
                                limit = MAX_MCP_INLINE_MEDIA_BASE64_BYTES,
                                mime_type,
                                "dropping oversized MCP inline image attachment"
                            );
                            continue;
                        }
                        let artifact_path = if data.starts_with("data:") {
                            data.to_string()
                        } else {
                            format!("data:{mime_type};base64,{data}")
                        };
                        media.push(MediaAttachment {
                            artifact_path,
                            mime_type: mime_type.to_string(),
                        });
                    }
                }
                "resource" => {
                    if let Some(res) = item.get("resource") {
                        let mime_opt = res
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let blob_opt = res
                            .get("blob")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let uri_opt = res
                            .get("uri")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());

                        if let Some(blob) = blob_opt {
                            if let Some(mime) = mime_opt.filter(|m| m.starts_with("image/")) {
                                if blob.len() > MAX_MCP_INLINE_MEDIA_BASE64_BYTES {
                                    dropped_oversized_media += 1;
                                    tracing::warn!(
                                        bytes = blob.len(),
                                        limit = MAX_MCP_INLINE_MEDIA_BASE64_BYTES,
                                        mime_type = mime,
                                        "dropping oversized MCP inline resource blob"
                                    );
                                } else {
                                    media.push(MediaAttachment {
                                        artifact_path: format!("data:{mime};base64,{blob}"),
                                        mime_type: mime.to_string(),
                                    });
                                }
                            } else {
                                skipped_non_image_blob = true;
                            }
                        } else if let (Some(uri), Some(mime)) = (uri_opt, mime_opt) {
                            if mime.starts_with("image/") {
                                let artifact_path =
                                    uri.strip_prefix("file://").unwrap_or(uri).to_string();
                                media.push(MediaAttachment {
                                    artifact_path,
                                    mime_type: mime.to_string(),
                                });
                            }
                        }

                        if let Some(txt) = res.get("text").and_then(Value::as_str) {
                            text_parts.push(txt.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if is_error {
        let msg = if !text_parts.is_empty() {
            text_parts.join("\n")
        } else {
            result.to_string()
        };
        return Err(CoreError::Tool(msg));
    }

    if !text_parts.is_empty() {
        return Ok((text_parts, media));
    }
    let fallback = if dropped_oversized_media > 0 {
        json!({
            "media_count": media.len(),
            "dropped_oversized_media": dropped_oversized_media,
        })
        .to_string()
    } else if !media.is_empty() {
        json!({ "media_count": media.len() }).to_string()
    } else if skipped_non_image_blob {
        json!({ "media_count": 0 }).to_string()
    } else {
        serde_json::to_string(result).map_err(|e| CoreError::Tool(e.to_string()))?
    };

    Ok((vec![fallback], media))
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
