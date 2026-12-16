//! Portable `wasm32-unknown-unknown` guest for `agistack.ptc-wasm`.
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use agistack_ptc_wasm_contracts::{run_code_definition, RUN_CODE_TOOL};
use serde_json::{json, Value};

const PTC_PLUGIN_ID: &str = "agistack.ptc-wasm";
const TOPIC_HOST_PTC_EVAL: &str = "host.ptc.eval";

#[agistack_plugin(PtcWasmGuestFactory)]
#[derive(Default)]
pub struct PtcWasmGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for PtcWasmGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        _host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        if req.method == "GET" && req.relative_path == "/status" {
            return Ok(PluginHttpResponse {
                status: 200,
                headers: [("content-type".into(), "application/json".into())].into(),
                body: serde_json::to_vec(
                    &json!({ "ready": true, "engine": "wasmtime+quickjs-ng", "mode": "wasm_module" }),
                )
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
        if env.topic == TOPIC_TOOLS_CATALOG {
            let def = run_code_definition();
            let mut tools = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !tools
                .iter()
                .any(|t| t.get("name").and_then(Value::as_str) == Some(RUN_CODE_TOOL))
            {
                tools.push(json!({
                    "plugin_id": PTC_PLUGIN_ID,
                    "name": def.name,
                    "description": def.description,
                    "input_schema": def.input_schema,
                    "read_only": false,
                    "mutating": true,
                    "elevated": true,
                }));
            }
            env.payload["tools"] = Value::Array(tools);
            return Ok(env.payload);
        }

        if env.topic == tool_invoke_topic(RUN_CODE_TOOL) {
            return host.events_request(TOPIC_HOST_PTC_EVAL, env.payload).await;
        }

        Ok(Value::Null)
    }
}
