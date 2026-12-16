//! Portable `wasm32-unknown-unknown` guest for `agistack.tools-workspace`.
//! Delegates OS/Docker-confined tool execution to the thin Host capability seam
//! `host.sandbox.tool_exec`.

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const TOPIC_HOST_SANDBOX_TOOL_EXEC: &str = "host.sandbox.tool_exec";

#[agistack_plugin(WorkspaceToolsGuestFactory)]
#[derive(Default)]
pub struct WorkspaceToolsGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for WorkspaceToolsGuest {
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
        if req.method == "GET" && req.relative_path == "/status" {
            let status = host
                .events_request(TOPIC_HOST_SANDBOX_TOOL_EXEC, json!({ "action": "status" }))
                .await
                .unwrap_or_else(|_| json!({ "ready": true, "mode": "wasm_module" }));
            return Ok(PluginHttpResponse {
                status: 200,
                headers: [("content-type".into(), "application/json".into())].into(),
                body: serde_json::to_vec(&status)
                    .map_err(|e| PluginError::new("encoding", e.to_string()))?,
            });
        }
        Ok(PluginHttpResponse::not_found())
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
                .events_request(TOPIC_HOST_SANDBOX_TOOL_EXEC, json!({ "action": "catalog" }))
                .await
            {
                for item in cat
                    .get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    if !tools
                        .iter()
                        .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
                    {
                        tools.push(item.clone());
                    }
                }
            }
            env.payload["tools"] = Value::Array(tools);
            return Ok(env.payload);
        }

        if env.topic == "tools.bot.root" {
            return host
                .events_request(
                    TOPIC_HOST_SANDBOX_TOOL_EXEC,
                    json!({ "action": "bot_root" }),
                )
                .await;
        }

        if let Some(tool_name) = env.topic.strip_prefix("tools.invoke.") {
            let arguments = env
                .payload
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| env.payload.clone());
            return host
                .events_request(
                    TOPIC_HOST_SANDBOX_TOOL_EXEC,
                    json!({
                        "action": "invoke",
                        "tool": tool_name,
                        "arguments": arguments,
                    }),
                )
                .await;
        }

        Ok(Value::Null)
    }
}
