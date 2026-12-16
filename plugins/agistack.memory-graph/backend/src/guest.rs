//! Portable `wasm32-unknown-unknown` guest for `agistack.memory-graph`.
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_memory_graph_contracts::TOPIC_AGENT_SESSION_DISTILL;
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const MEMORY_PLUGIN_ID: &str = "agistack.memory-graph";
const TOPIC_HOST_MEMORY_OP: &str = "host.memory.op";

fn tool_definitions_json() -> Vec<Value> {
    vec![
        json!({
            "plugin_id": MEMORY_PLUGIN_ID,
            "name": "memory_save",
            "description": "Save a durable semantic memory note for the current project.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short memory title" },
                    "content": { "type": "string", "description": "Memory content" },
                    "tags": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title", "content"]
            },
            "read_only": false,
            "mutating": true,
            "elevated": false
        }),
        json!({
            "plugin_id": MEMORY_PLUGIN_ID,
            "name": "memory_search",
            "description": "Search saved memories by semantic and keyword similarity.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["query"]
            },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": MEMORY_PLUGIN_ID,
            "name": "graph_query",
            "description": "Query the project knowledge graph for entities and relationships.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Entity or fact query" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "required": ["query"]
            },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": MEMORY_PLUGIN_ID,
            "name": "graph_upsert",
            "description": "Insert or update entities and relationships in the project knowledge graph.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "source": { "type": "string" },
                    "source_type": { "type": "string" },
                    "relation": { "type": "string" },
                    "target": { "type": "string" },
                    "target_type": { "type": "string" },
                    "fact": { "type": "string" }
                },
                "required": ["source", "relation", "target"]
            },
            "read_only": false,
            "mutating": true,
            "elevated": false
        }),
    ]
}

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

fn map_seam_err(err: PluginError) -> Result<PluginHttpResponse, PluginError> {
    let msg = err.message;
    let status =
        if err.code.contains("permission") || msg.contains("denied") || msg.contains("forbidden") {
            403
        } else if msg.contains("not found")
            || msg.contains("was deleted")
            || msg.contains("no longer exists")
        {
            404
        } else if msg.contains("required") || msg.contains("invalid") {
            400
        } else {
            500
        };
    json_resp(status, &json!({ "error": msg }))
}

#[agistack_plugin(MemoryGraphGuestFactory)]
#[derive(Default)]
pub struct MemoryGraphGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for MemoryGraphGuest {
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
        match (req.method.as_str(), path) {
            ("GET", "/memories") => {
                let payload = json!({
                    "action": "list",
                    "project_id": req.query.get("project_id"),
                    "q": req.query.get("q"),
                    "limit": req.query.get("limit").and_then(|s| s.parse::<usize>().ok()),
                });
                match host.events_request(TOPIC_HOST_MEMORY_OP, payload).await {
                    Ok(v) => json_resp(200, &v),
                    Err(e) => map_seam_err(e),
                }
            }
            ("POST", "/memories") => {
                let body: Value = serde_json::from_slice(&req.body)
                    .map_err(|e| PluginError::new("bad_request", format!("invalid JSON: {e}")))?;
                let payload = json!({ "action": "create", "body": body });
                match host.events_request(TOPIC_HOST_MEMORY_OP, payload).await {
                    Ok(v) => json_resp(200, &v),
                    Err(e) => map_seam_err(e),
                }
            }
            ("DELETE", p) if p.starts_with("/memories/") => {
                let id = p.trim_start_matches("/memories/");
                if id.is_empty() || id.contains('/') {
                    return json_resp(400, &json!({ "error": "memory id is required" }));
                }
                let payload = json!({ "action": "delete", "id": id });
                match host.events_request(TOPIC_HOST_MEMORY_OP, payload).await {
                    Ok(v) => json_resp(200, &v),
                    Err(e) => map_seam_err(e),
                }
            }
            ("GET", "/graph") => {
                let payload = json!({
                    "action": "graph",
                    "project_id": req.query.get("project_id"),
                });
                match host.events_request(TOPIC_HOST_MEMORY_OP, payload).await {
                    Ok(v) => json_resp(200, &v),
                    Err(e) => map_seam_err(e),
                }
            }
            ("POST", p) if p.starts_with("/distill/") => {
                let sid = p.trim_start_matches("/distill/");
                if sid.is_empty() || sid.contains('/') {
                    return json_resp(400, &json!({ "error": "session_id is required" }));
                }
                match host
                    .events_request(TOPIC_AGENT_SESSION_DISTILL, json!({ "session_id": sid }))
                    .await
                {
                    Ok(v) => json_resp(200, &v),
                    Err(e) => map_seam_err(e),
                }
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }

    async fn handle_event(
        &self,
        mut env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        if env.topic == TOPIC_TOOLS_CATALOG {
            let mut tools = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for def in tool_definitions_json() {
                let name = def.get("name").and_then(Value::as_str).unwrap_or_default();
                if !tools
                    .iter()
                    .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
                {
                    tools.push(def);
                }
            }
            env.payload["tools"] = Value::Array(tools);
            return Ok(env.payload);
        }

        for tool_name in [
            "memory_save",
            "memory_search",
            "graph_query",
            "graph_upsert",
        ] {
            if env.topic == tool_invoke_topic(tool_name) {
                return host
                    .events_request(
                        TOPIC_HOST_MEMORY_OP,
                        json!({
                            "action": "tool_call",
                            "tool": tool_name,
                            "session_id": env.payload.get("session_id"),
                            "arguments": env.payload.get("arguments").cloned().unwrap_or(env.payload),
                        }),
                    )
                    .await;
            }
        }

        Ok(Value::Null)
    }
}
