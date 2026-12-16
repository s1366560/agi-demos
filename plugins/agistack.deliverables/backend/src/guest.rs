//! Portable `wasm32-unknown-unknown` guest for `agistack.deliverables`.
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_TOOLS_CATALOG,
};
use agistack_deliverables_contracts::{
    DeliverableDto, DELIVERABLES_PLUGIN_ID, PRESENT_DELIVERABLE_TOOL,
};
use agistack_dev_workspace_contracts::{
    DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_CHANGES, TOPIC_WORKSPACE_REVERT,
};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

#[agistack_plugin(DeliverablesWasmFactory)]
#[derive(Default)]
pub struct DeliverablesGuest;

fn kv_key(session_id: &str) -> String {
    format!("deliverables:{session_id}")
}

fn ok_json(value: &impl serde::Serialize) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status: 200,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(value).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

fn error_json(status: u16, msg: &str) -> PluginHttpResponse {
    PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default(),
    }
}

fn tool_schema() -> Value {
    json!({
        "plugin_id": DELIVERABLES_PLUGIN_ID,
        "name": PRESENT_DELIVERABLE_TOOL,
        "description": "Present a structured deliverable card (code diff, report, table, artifact) to the user.",
        "input_schema": {
            "type": "object",
            "required": ["title", "kind", "content"],
            "properties": {
                "title": { "type": "string" },
                "kind": { "type": "string" },
                "content": { "type": "string" },
                "path": { "type": "string" }
            }
        },
        "read_only": false,
        "mutating": false,
        "elevated": false,
    })
}

async fn authorize_session(host: &GuestHostApi, session_id: &str) -> Result<(), PluginError> {
    if session_id.trim().is_empty() {
        return Err(PluginError::new("invalid_session", "missing session_id"));
    }
    host.events_request(
        TOPIC_AGENT_CMD_AUTHORIZE,
        json!({ "session_id": session_id }),
    )
    .await?;
    Ok(())
}

async fn load_items(
    host: &GuestHostApi,
    session_id: &str,
) -> Result<Vec<DeliverableDto>, PluginError> {
    match host.storage_get(&kv_key(session_id)).await? {
        Some(val) => serde_json::from_value(val)
            .map_err(|e| PluginError::new("storage_decode", e.to_string())),
        None => Ok(Vec::new()),
    }
}

#[async_trait(?Send)]
impl AgiStackPlugin for DeliverablesGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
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
            arr.push(tool_schema());
            env.payload["tools"] = Value::Array(arr);
            return Ok(env.payload);
        }

        if env.topic == TOPIC_AGENT_SESSION_DELETED {
            if env.source_plugin == AGENT_RUNTIME_PLUGIN_ID {
                if let Some(sid) = env
                    .payload
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let _ = host.storage_delete(&kv_key(sid)).await;
                }
            }
            return Ok(Value::Null);
        }

        if env.topic == tool_invoke_topic(PRESENT_DELIVERABLE_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            if !env.caller_superadmin {
                authorize_session(host, sid).await?;
            }
            let args = env
                .payload
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::new("invalid_args", "missing title"))?
                .to_string();
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("invalid_args", "missing kind"))?
                .to_string();
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("invalid_args", "missing content"))?
                .to_string();
            let path = args.get("path").and_then(Value::as_str).map(str::to_string);
            let now_ms = host.clock_now_ms().await?;

            let mut items = load_items(host, sid).await?;
            let item = DeliverableDto {
                id: format!("deliv-{now_ms}-{}", items.len() + 1),
                session_id: sid.to_string(),
                title,
                kind,
                content,
                path,
                created_at_ms: now_ms,
            };
            items.push(item.clone());
            let encoded = serde_json::to_value(&items)
                .map_err(|e| PluginError::new("storage_encode", e.to_string()))?;
            host.storage_set(&kv_key(sid), encoded).await?;
            let out = serde_json::to_string(&item).unwrap_or_default();
            return Ok(json!({ "output": out }));
        }

        Ok(Value::Null)
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        match (req.method.as_str(), req.relative_path.as_str()) {
            ("GET", path) if path.starts_with("/sessions/") && path.ends_with("/deliverables") => {
                let sid = req
                    .path_params
                    .get("id")
                    .map(String::as_str)
                    .unwrap_or_else(|| {
                        path.trim_start_matches("/sessions/")
                            .trim_end_matches("/deliverables")
                    });
                if let Err(err) = authorize_session(host, sid).await {
                    return Ok(error_json(403, &err.message));
                }
                let items = load_items(host, sid).await?;
                ok_json(&items)
            }
            ("GET", "/changes") => {
                let payload = json!({
                    "workspace_id": req.query.get("workspace_id"),
                });
                match host
                    .events_request_to(DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_CHANGES, payload)
                    .await
                {
                    Ok(res) => ok_json(&res),
                    Err(err) => Ok(error_json(503, &err.message)),
                }
            }
            ("POST", "/revert") => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                match host
                    .events_request_to(DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_REVERT, body)
                    .await
                {
                    Ok(res) => ok_json(&res),
                    Err(err) => Ok(error_json(503, &err.message)),
                }
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }
}
