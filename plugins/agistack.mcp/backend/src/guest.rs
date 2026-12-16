//! Portable `wasm32-unknown-unknown` guest for `agistack.mcp`.
//! Delegates live stdio/HTTP/WS MCP client multiplexing to the thin Host seam
//! `host.mcp.op`.

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const TOPIC_HOST_MCP_OP: &str = "host.mcp.op";

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

fn map_err(err: PluginError) -> Result<PluginHttpResponse, PluginError> {
    let status = if err.code.contains("permission") || err.message.contains("denied") {
        403
    } else if err.message.contains("not found") {
        404
    } else {
        400
    };
    json_resp(status, &json!({ "error": err.message }))
}

#[agistack_plugin(McpClientGuestFactory)]
#[derive(Default)]
pub struct McpClientGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for McpClientGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        let path = req.relative_path.as_str();
        let body: Value = if req.body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&req.body)
                .map_err(|e| PluginError::new("bad_request", format!("invalid JSON: {e}")))?
        };

        let op = match (req.method.as_str(), path) {
            ("GET", "/capabilities") => json!({ "action": "capabilities" }),
            ("GET", "/servers") => json!({ "action": "list_servers" }),
            ("POST", "/servers") => json!({ "action": "connect_server", "body": body }),
            ("DELETE", p) if p.starts_with("/servers/") => {
                let name = p.trim_start_matches("/servers/");
                json!({ "action": "disconnect_server", "name": name })
            }
            ("POST", p) if p.starts_with("/servers/") && p.ends_with("/reload") => {
                let name = p
                    .trim_start_matches("/servers/")
                    .trim_end_matches("/reload");
                json!({ "action": "reload_server", "name": name })
            }
            ("POST", "/execd/mount") => json!({ "action": "execd_mount", "body": body }),
            _ => return Ok(PluginHttpResponse::not_found()),
        };

        match host.events_request(TOPIC_HOST_MCP_OP, op).await {
            Ok(v) => json_resp(200, &v),
            Err(e) => map_err(e),
        }
    }

    async fn handle_event(
        &self,
        mut env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        if env.topic == "tools.catalog" {
            let mut tools = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Ok(cat) = host
                .events_request(TOPIC_HOST_MCP_OP, json!({ "action": "catalog" }))
                .await
            {
                for item in cat
                    .get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    tools.push(item.clone());
                }
            }
            env.payload["tools"] = Value::Array(tools);
            return Ok(env.payload);
        }

        if env.topic == "mcp.server.connect" {
            return host
                .events_request(
                    TOPIC_HOST_MCP_OP,
                    json!({ "action": "connect_server", "body": env.payload }),
                )
                .await;
        }
        if env.topic == "mcp.server.disconnect" {
            return host
                .events_request(
                    TOPIC_HOST_MCP_OP,
                    json!({
                        "action": "disconnect_server",
                        "name": env.payload.get("name"),
                    }),
                )
                .await;
        }
        if env.topic == "tools.invoke.bot_mcp" {
            return host
                .events_request(
                    TOPIC_HOST_MCP_OP,
                    json!({ "action": "bot_mcp", "payload": env.payload }),
                )
                .await;
        }

        Ok(Value::Null)
    }
}
