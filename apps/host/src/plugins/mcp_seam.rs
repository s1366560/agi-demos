//! Thin Host capability seam (`host.mcp.op`) exposing `agistack_mcp::McpManager`
//! (live stdio / Streamable HTTP / WebSocket MCP multiplexing) to the portable
//! `agistack.mcp` `wasm_module` plugin.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::ToolHost;
use agistack_mcp::{McpManager, McpServerConfig, McpTransportConfig};
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_MCP_OP: &str = "host.mcp.op";

fn parse_server_config(v: &Value) -> Result<McpServerConfig, RuntimeError> {
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RuntimeError::Other("missing MCP server name".into()))?
        .to_string();
    let kind = v
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("stdio")
        .to_ascii_lowercase();
    let call_timeout_ms = v
        .get("call_timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000);
    let transport = match kind.as_str() {
        "http" | "streamable_http" => {
            let url = v
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| RuntimeError::Other("http transport requires url".into()))?
                .to_string();
            let bearer_token = v
                .get("bearer_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let headers = v
                .get("headers")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            McpTransportConfig::StreamableHttp {
                url,
                headers,
                bearer_token,
            }
        }
        "ws" | "websocket" => {
            let url = v
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| RuntimeError::Other("ws transport requires url".into()))?
                .to_string();
            let bearer_token = v
                .get("bearer_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            McpTransportConfig::WebSocket { url, bearer_token }
        }
        _ => {
            let command = v
                .get("command")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| RuntimeError::Other("stdio transport requires command".into()))?
                .to_string();
            let args = v
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let env = v
                .get("env")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = v.get("cwd").and_then(Value::as_str).map(str::to_string);
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            }
        }
    };
    Ok(McpServerConfig {
        name,
        transport,
        call_timeout_ms,
        enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
    })
}

pub(crate) fn register_host_mcp_seam(
    manager: &Arc<PluginManager>,
    config_file: PathBuf,
    is_cloud: bool,
) {
    let mcp = Arc::new(McpManager::new().with_config_file(config_file));
    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_MCP_OP,
        Arc::new(move |env| {
            let mcp = Arc::clone(&mcp);
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "capabilities" => Ok(json!({
                        "can_manage": true,
                        "transports": if is_cloud {
                            vec!["http", "ws"]
                        } else {
                            vec!["stdio", "http", "ws"]
                        },
                        "execd_modes": if is_cloud {
                            vec!["docker", "ssh"]
                        } else {
                            vec!["local", "docker", "ssh"]
                        },
                    })),
                    "list_servers" => {
                        let summaries = mcp.server_summaries().await;
                        let list: Vec<Value> = summaries
                            .into_iter()
                            .map(|(cfg, tool_count)| {
                                let transport = match cfg.transport {
                                    McpTransportConfig::Stdio { .. } => "stdio",
                                    McpTransportConfig::StreamableHttp { .. } => "http",
                                    McpTransportConfig::WebSocket { .. } => "ws",
                                };
                                json!({
                                    "name": cfg.name,
                                    "transport": transport,
                                    "enabled": cfg.enabled,
                                    "tool_count": tool_count,
                                })
                            })
                            .collect();
                        Ok(json!({ "servers": list }))
                    }
                    "connect_server" => {
                        let body = env.payload.get("body").unwrap_or(&env.payload);
                        let cfg = parse_server_config(body)?;
                        if is_cloud && matches!(cfg.transport, McpTransportConfig::Stdio { .. }) {
                            return Err(RuntimeError::Other(
                                "denied: stdio MCP transport is disabled in cloud profile".into(),
                            ));
                        }
                        let name = cfg.name.clone();
                        let count = mcp
                            .connect_server(cfg)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "name": name, "connected": true, "tool_count": count }))
                    }
                    "disconnect_server" => {
                        let name = env
                            .payload
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing server name".into()))?;
                        let removed = mcp.disconnect_server(name).await;
                        Ok(json!({ "name": name, "disconnected": removed }))
                    }
                    "reload_server" => {
                        let name = env
                            .payload
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing server name".into()))?;
                        let summaries = mcp.server_summaries().await;
                        let cfg = summaries
                            .into_iter()
                            .find_map(|(c, _)| (c.name == name).then_some(c))
                            .ok_or_else(|| {
                                RuntimeError::Other(format!("MCP server not found: {name}"))
                            })?;
                        let count = mcp
                            .connect_server(cfg)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "name": name, "reloaded": true, "tool_count": count }))
                    }
                    "catalog" => {
                        let defs: Vec<Value> = mcp
                            .tool_definitions()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|d| {
                                json!({
                                    "plugin_id": "agistack.mcp",
                                    "name": d.name,
                                    "description": d.description,
                                    "input_schema": d.input_schema,
                                })
                            })
                            .collect();
                        Ok(json!({ "tools": defs }))
                    }
                    "bot_mcp" => {
                        let summaries = mcp.server_summaries().await;
                        Ok(json!({ "servers": summaries.len() }))
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.mcp.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
