//! Zero-privilege `agistack.subagent-team` plugin:
//! Hierarchical subagent spawning and collaborative team task board orchestration.

use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_core::agent::session::{SessionEventPayload, SubagentCatalogEntry};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use agistack_subagent_team_contracts::{
    CANCEL_SUBAGENT_TOOL, LIST_SUBAGENTS_TOOL, SPAWN_SUBAGENT_TOOL, TEAM_TASK_TOOLS,
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT, WAIT_SUBAGENT_TOOL,
};
use serde_json::{json, Value};

pub const TEAM_PLUGIN_ID: &str = "agistack.subagent-team";

#[agistack_plugin(SubagentTeamFactory)]
#[derive(Debug, Default, Clone, Copy)]
pub struct SubagentTeamPlugin;

fn catalog_tools(can_spawn: bool) -> Vec<Value> {
    let mut arr = Vec::new();
    if can_spawn {
        arr.push(json!({
            "plugin_id": TEAM_PLUGIN_ID,
            "name": SPAWN_SUBAGENT_TOOL,
            "description": "Spawn or zero-copy fork an isolated child subagent (supports wait=false and external_backend).",
            "input_schema": {
                "type": "object",
                "required": ["prompt"],
                "properties": {
                    "prompt": { "type": "string" },
                    "preset_id": { "type": "string" },
                    "role": { "type": "string" },
                    "mode": { "type": "string", "enum": ["fork", "spawn", "external"] },
                    "external_backend": { "type": "string" },
                    "wait": { "type": "boolean" },
                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                    "max_steps": { "type": "integer", "minimum": 1 },
                    "writable_scopes": { "type": "array", "items": { "type": "string" } }
                }
            },
            "read_only": false,
            "mutating": true,
            "elevated": false,
        }));
    }
    arr.push(json!({
        "plugin_id": TEAM_PLUGIN_ID,
        "name": WAIT_SUBAGENT_TOOL,
        "description": "Wait for a background subagent to settle and return its summary.",
        "input_schema": {
            "type": "object",
            "required": ["target"],
            "properties": { "target": { "type": "string" } }
        },
        "read_only": true,
        "mutating": false,
        "elevated": false,
    }));
    arr.push(json!({
        "plugin_id": TEAM_PLUGIN_ID,
        "name": LIST_SUBAGENTS_TOOL,
        "description": "List subagents in this session tree.",
        "input_schema": { "type": "object", "properties": {} },
        "read_only": true,
        "mutating": false,
        "elevated": false,
    }));
    arr.push(json!({
        "plugin_id": TEAM_PLUGIN_ID,
        "name": CANCEL_SUBAGENT_TOOL,
        "description": "Cancel an active subagent and all of its descendants.",
        "input_schema": {
            "type": "object",
            "required": ["target"],
            "properties": { "target": { "type": "string" } }
        },
        "read_only": false,
        "mutating": false,
        "elevated": false,
    }));
    arr
}

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
impl AgiStackPlugin for SubagentTeamPlugin {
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
                body: serde_json::to_vec(&json!({ "plugin_id": TEAM_PLUGIN_ID, "active": true }))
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
            let mut arr = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let can_spawn = env
                .payload
                .get("can_spawn")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            arr.extend(catalog_tools(can_spawn));
            env.payload["tools"] = Value::Array(arr);
            return Ok(env.payload);
        }

        for tool in TEAM_TASK_TOOLS {
            if env.topic == tool_invoke_topic(tool) {
                return crate::team_tasks::validate_team_task(tool, &env);
            }
        }

        if env.topic == tool_invoke_topic(SPAWN_SUBAGENT_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let mut req_payload = env
                .payload
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let role_label = req_payload
                .get("role")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("subagent")
                .to_string();
            if let Some(obj) = req_payload.as_object_mut() {
                obj.insert("parent_session_id".into(), json!(sid));
            }
            let res = host
                .events_request(TOPIC_AGENT_SUBAGENT_SPAWN, req_payload)
                .await?;
            return Ok(build_spawn_tool_reply(sid, &role_label, &res));
        }

        for (tool_name, target_topic) in [
            (WAIT_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_WAIT),
            (LIST_SUBAGENTS_TOOL, TOPIC_AGENT_SUBAGENT_LIST),
            (CANCEL_SUBAGENT_TOOL, TOPIC_AGENT_SUBAGENT_CANCEL),
        ] {
            if env.topic == tool_invoke_topic(tool_name) {
                let sid = env
                    .payload
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let mut req_payload = env
                    .payload
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if let Some(obj) = req_payload.as_object_mut() {
                    obj.insert("session_id".into(), json!(sid));
                }
                let res = host.events_request(target_topic, req_payload).await?;
                return Ok(
                    json!({ "output": serde_json::to_string_pretty(&res).unwrap_or_default() }),
                );
            }
        }

        Err(PluginError::new(
            "unknown_topic",
            format!("unsupported topic '{}'", env.topic),
        ))
    }
}

fn build_spawn_tool_reply(sid: &str, role_label: &str, res: &Value) -> Value {
    let mut reply = json!({
        "output": serde_json::to_string_pretty(res).unwrap_or_default()
    });
    let Some(child_id) = res
        .get("child_session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return reply;
    };
    let path = res.get("path").and_then(Value::as_str).unwrap_or("");
    let preset_id = res
        .get("preset_id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let ev = SessionEventPayload::SubagentCatalogAdded {
        entry: SubagentCatalogEntry {
            child_session_id: child_id.to_string(),
            parent_session_id: sid.to_string(),
            name: if path.is_empty() {
                role_label.to_string()
            } else {
                path.to_string()
            },
            mode: preset_id.to_string(),
            label: format!("{role_label} ({preset_id})"),
        },
    };
    if let Ok(ev_val) = serde_json::to_value(&ev) {
        reply["session_events"] = Value::Array(vec![ev_val]);
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_spawn_creates_a_child_catalog_event() {
        let pending = build_spawn_tool_reply("parent", "reviewer", &json!({"child_session_id":""}));
        assert!(pending.get("session_events").is_none());
        let reply = build_spawn_tool_reply(
            "parent",
            "reviewer",
            &json!({"child_session_id":"child", "preset_id":"audit","path":"review/1"}),
        );
        let event: SessionEventPayload =
            serde_json::from_value(reply["session_events"][0].clone()).unwrap();
        let SessionEventPayload::SubagentCatalogAdded { entry } = event else {
            panic!("spawn did not emit the child catalog event")
        };
        assert_eq!(entry.parent_session_id, "parent");
        assert_eq!(entry.child_session_id, "child");
        assert_eq!(entry.name, "review/1");
        assert_eq!(entry.mode, "audit");
    }
}
