//! Portable `wasm32-unknown-unknown` guest for `agistack.deliverables`.
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_TOOLS_CATALOG,
};
use agistack_deliverables_contracts::{
    DeliverableDto, DELIVERABLES_PLUGIN_ID, PRESENT_DELIVERABLE_TOOL,
};
use agistack_dev_workspace_contracts::{
    RevertFileRequest, ReviewRequest, ReviewResponse, WorkspaceSnapshot, DEV_WORKSPACE_PLUGIN_ID,
    TOPIC_WORKSPACE_CHANGES, TOPIC_WORKSPACE_REVERT, TOPIC_WORKSPACE_SNAPSHOT,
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
    let authorized = host
        .events_request(
            TOPIC_AGENT_CMD_AUTHORIZE,
            json!({ "session_id": session_id }),
        )
        .await?;
    if authorized["session_id"].as_str() != Some(session_id) {
        return Err(PluginError::new(
            "invalid_session",
            "session authorization mismatch",
        ));
    }
    Ok(())
}

async fn review(
    host: &GuestHostApi,
    session_id: Option<String>,
    file: Option<RevertFileRequest>,
) -> Result<PluginHttpResponse, PluginError> {
    let snapshot = host
        .events_request_to(DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_SNAPSHOT, json!({}))
        .await;
    let Some(snapshot) = snapshot
        .ok()
        .and_then(|s| serde_json::from_value::<WorkspaceSnapshot>(s).ok())
        .filter(|s| !s.workspace_id.is_empty() && s.revision != 0 && s.roots.contains(&s.root))
    else {
        return Ok(error_json(503, "workspace unavailable"));
    };
    if file
        .as_ref()
        .is_some_and(|f| f.revision != Some(snapshot.revision) || f.file_version.is_none())
    {
        return Ok(error_json(409, "refresh the review"));
    }
    let write = file.is_some();
    let topic = if write {
        TOPIC_WORKSPACE_REVERT
    } else {
        TOPIC_WORKSPACE_CHANGES
    };
    let result = host
        .events_request_to(
            DEV_WORKSPACE_PLUGIN_ID,
            topic,
            json!(ReviewRequest {
                session_id,
                snapshot,
                file
            }),
        )
        .await;
    match result.ok().and_then(|v| serde_json::from_value(v).ok()) {
        Some(ReviewResponse::Changes(items)) if !write => ok_json(&items),
        Some(ReviewResponse::Reverted { path, reverted }) if write => {
            ok_json(&json!({"path":path,"reverted":reverted}))
        }
        Some(ReviewResponse::Conflict) => Ok(error_json(409, "workspace or file changed")),
        Some(ReviewResponse::InvalidPath) => Ok(error_json(400, "invalid file or folder")),
        Some(ReviewResponse::Forbidden) => Ok(error_json(403, "workspace access denied")),
        _ => Ok(error_json(503, "workspace unavailable")),
    }
}

mod records;
async fn legacy_items(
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
                    records::clear(host, sid).await?;
                }
            }
            return Ok(Value::Null);
        }

        if env.topic == tool_invoke_topic(PRESENT_DELIVERABLE_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            authorize_session(host, sid).await?;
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

            let id = env.payload["call_id"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PluginError::new("invalid_args", "missing tool call_id"))?;
            let item = DeliverableDto {
                id: format!("call-{id}"),
                session_id: sid.to_string(),
                title,
                kind,
                content,
                path,
                created_at_ms: now_ms,
            };
            let item = records::append(host, item).await?;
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
                records::read(host, sid, &req.query).await
            }
            ("GET", "/changes") => review(host, req.query.get("session_id").cloned(), None).await,
            ("POST", "/revert") => match serde_json::from_slice(&req.body) {
                Ok(file) => review(host, req.query.get("session_id").cloned(), Some(file)).await,
                Err(_) => Ok(error_json(400, "invalid revert request")),
            },
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }
}
