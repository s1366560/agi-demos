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
            "description": "Spawn or fork an isolated child. Preserve its child_session_id. An active child is still running even when wait was requested. A child awaiting human input is unfinished. Do not respawn it or treat its pause as a success.",
            "input_schema": {
                "type": "object",
                "required": ["prompt"],
                "additionalProperties": false,
                "properties": {
                    "prompt": { "type": "string" },
                    "preset_id": { "type": "string" },
                    "role": { "type": "string" },
                    "mode": { "type": "string", "enum": ["fork", "spawn", "external"] },
                    "external_backend": { "type": "string" },
                    "wait": { "type": "boolean" },
                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                    "max_steps": { "type": "integer", "minimum": 1, "maximum": u32::MAX },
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
        "description": "Return a child result or a pending human decision. For pending, wait again on the original target. For awaiting_human, show the child_session_id and stop_reason to its owner. Do not repeat the task.",
        "input_schema": {
            "type": "object",
            "required": ["target"],
            "additionalProperties": false,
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
        "input_schema": { "type": "object", "properties": {}, "additionalProperties": false },
        "read_only": true,
        "mutating": false,
        "elevated": false,
    }));
    arr.push(json!({
        "plugin_id": TEAM_PLUGIN_ID,
        "name": CANCEL_SUBAGENT_TOOL,
        "description": "Cancel an active subtree or end a direct child paused for supervision. Use its original child_session_id.",
        "input_schema": {
            "type": "object",
            "required": ["target"],
            "additionalProperties": false,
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
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        if req.method == "GET" && req.relative_path == "/status" {
            if req.query.get("view").is_some_and(|v| v == "failures") {
                let Some(sid) = req.query.get("session_id").filter(|s| !s.trim().is_empty()) else {
                    return Ok(PluginHttpResponse::not_found());
                };
                // Reuse the tenant-fenced, read-only Agent request. Do not expose
                // child identities, prompts, paths or output to the notification.
                let rows = host
                    .events_request(TOPIC_AGENT_SUBAGENT_LIST, json!({"session_id":sid}))
                    .await;
                let result = rows.as_ref().ok().and_then(failure_count);
                return Ok(PluginHttpResponse {
                    status: if result.is_some() { 200 } else { 403 },
                    headers: [
                        ("content-type".into(), "application/json".into()),
                        ("cache-control".into(), "no-store".into()),
                    ]
                    .into(),
                    body: json!(result).to_string().into_bytes(),
                });
            }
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
                return crate::team_tasks::execute_team_task(tool, &env);
            }
        }

        if env.topic == tool_invoke_topic(SPAWN_SUBAGENT_TOOL) {
            let (sid, mut req_payload) = checked_request(SPAWN_SUBAGENT_TOOL, &env)?;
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
                let (sid, mut req_payload) = checked_request(tool_name, &env)?;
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

fn failure_count(rows: &Value) -> Option<usize> {
    Some(
        rows["subagents"]
            .as_array()?
            .iter()
            .filter(|row| row["status"] == "failed")
            .count(),
    )
}

// Treat both session identity and argument shape as part of the tool contract.
// A malformed request must not silently inherit a default session or spawn mode.
fn checked_request<'a>(
    tool: &str,
    env: &'a EventEnvelope,
) -> Result<(&'a str, Value), PluginError> {
    let sid = crate::team_tasks::bound_session(tool, env)?;
    let schema = catalog_tools(true)
        .into_iter()
        .find(|def| def["name"] == tool)
        .and_then(|mut def| def.get_mut("input_schema").map(Value::take))
        .ok_or_else(|| PluginError::new("missing_schema", "unknown subagent tool"))?;
    let args = &env.payload["arguments"];
    agistack_runtime::validate_json_schema(&schema, args, "$")
        .map_err(|e| PluginError::new("invalid_arguments", e))?;
    for key in ["prompt", "target"] {
        if args
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| value.trim().is_empty())
        {
            return Err(PluginError::new(
                "invalid_arguments",
                format!("empty {key}"),
            ));
        }
    }
    Ok((sid, args.clone()))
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
    fn subagent_commands_require_the_invoking_session_and_agent() {
        let caller = agistack_runtime::PrincipalContext {
            user_id: "session:lead".into(),
            auth_method: "session_tool".into(),
            ..agistack_runtime::PrincipalContext::anonymous("tenant-a")
        };
        for tool in [
            SPAWN_SUBAGENT_TOOL,
            WAIT_SUBAGENT_TOOL,
            CANCEL_SUBAGENT_TOOL,
            LIST_SUBAGENTS_TOOL,
        ] {
            let args = match tool {
                SPAWN_SUBAGENT_TOOL => json!({"prompt":"check"}),
                LIST_SUBAGENTS_TOOL => json!({}),
                _ => json!({"target":"child"}),
            };
            let original = agistack_runtime::EventEnvelope::new(
                tool_invoke_topic(tool),
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                &caller,
                json!({"tool":tool, "session_id":"lead", "arguments":args}),
            );
            let mut env: EventEnvelope =
                serde_json::from_value(serde_json::to_value(original).unwrap()).unwrap();
            assert_eq!(checked_request(tool, &env).unwrap().0, "lead");
            env.payload["session_id"] = json!("other");
            assert!(checked_request(tool, &env).is_err());
            env.payload["session_id"] = json!("lead");
            env.source_plugin = "unrelated.plugin".into();
            assert!(checked_request(tool, &env).is_err());
        }
    }

    #[test]
    fn failure_count_excludes_active_and_settled_agents_and_all_content() {
        let rows = json!({"subagents":[{"status":"failed","summary":"private"},{"status":"active"},{"status":"settled"}]});
        assert_eq!(failure_count(&rows), Some(1));
        assert_eq!(failure_count(&json!({})), None);
    }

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
