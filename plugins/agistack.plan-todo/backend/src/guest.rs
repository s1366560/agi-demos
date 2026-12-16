//! Portable `wasm32-unknown-unknown` guest for `agistack.plan-todo`.
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use agistack_plan_todo_contracts::{
    ExecutionMode, PersistedPlanState, PlanDocument, PlanStatus, TodoItem, SUBMIT_PLAN_TOOL,
    TODO_READ_TOOL, TODO_WRITE_TOOL, TOPIC_PLAN_APPROVED, TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET,
    TOPIC_PLAN_MODE_SET, TOPIC_PLAN_UPDATED,
};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const PLUGIN_ID: &str = "agistack.plan-todo";

#[agistack_plugin(PlanTodoWasmFactory)]
#[derive(Default)]
pub struct PlanTodoGuest;

fn plan_key(sid: &str) -> String {
    format!("plan:{sid}")
}

fn todo_key(sid: &str) -> String {
    format!("todos:{sid}")
}

fn ok_json(value: &impl serde::Serialize) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status: 200,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(value).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

fn err_json(status: u16, msg: &str) -> PluginHttpResponse {
    PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default(),
    }
}

async fn authorize(host: &GuestHostApi, sid: &str) -> Result<(), PluginError> {
    if sid.trim().is_empty() {
        return Err(PluginError::new("invalid_session", "missing session_id"));
    }
    host.events_request(TOPIC_AGENT_CMD_AUTHORIZE, json!({ "session_id": sid }))
        .await?;
    Ok(())
}

async fn load_state(host: &GuestHostApi, sid: &str) -> Result<PersistedPlanState, PluginError> {
    match host.storage_get(&plan_key(sid)).await? {
        Some(v) => {
            serde_json::from_value(v).map_err(|e| PluginError::new("storage_decode", e.to_string()))
        }
        None => Ok(PersistedPlanState {
            session_id: sid.to_string(),
            mode: ExecutionMode::Execute,
            plan: None,
            updated_at_ms: 0,
        }),
    }
}

async fn save_state(host: &GuestHostApi, state: &PersistedPlanState) -> Result<(), PluginError> {
    let val = serde_json::to_value(state)
        .map_err(|e| PluginError::new("storage_encode", e.to_string()))?;
    host.storage_set(&plan_key(&state.session_id), val).await
}

async fn load_todos(host: &GuestHostApi, sid: &str) -> Result<Vec<TodoItem>, PluginError> {
    match host.storage_get(&todo_key(sid)).await? {
        Some(v) => {
            serde_json::from_value(v).map_err(|e| PluginError::new("storage_decode", e.to_string()))
        }
        None => Ok(Vec::new()),
    }
}

fn catalog_tools() -> Vec<Value> {
    vec![
        json!({
            "plugin_id": PLUGIN_ID,
            "name": SUBMIT_PLAN_TOOL,
            "description": "Submit a structured markdown implementation plan for user approval.",
            "input_schema": {
                "type": "object",
                "required": ["title", "content_markdown"],
                "properties": {
                    "title": { "type": "string" },
                    "content_markdown": { "type": "string" }
                }
            },
            "read_only": false,
            "mutating": false,
            "elevated": false,
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": TODO_READ_TOOL,
            "description": "Read the current session todo checklist.",
            "input_schema": { "type": "object", "properties": {} },
            "read_only": true,
            "mutating": false,
            "elevated": false,
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": TODO_WRITE_TOOL,
            "description": "Replace the current session todo checklist.",
            "input_schema": {
                "type": "object",
                "required": ["todos"],
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["id", "content", "status"],
                            "properties": {
                                "id": { "type": "string" },
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            }
                        }
                    }
                }
            },
            "read_only": false,
            "mutating": false,
            "elevated": false,
        }),
    ]
}

#[async_trait(?Send)]
impl AgiStackPlugin for PlanTodoGuest {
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
        let topic = env.topic.as_str();
        if topic == TOPIC_TOOLS_CATALOG {
            let mut arr = env
                .payload
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            arr.extend(catalog_tools());
            env.payload["tools"] = Value::Array(arr);
            return Ok(env.payload);
        }

        if topic == TOPIC_PROMPT_ASSEMBLE {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !sid.is_empty() {
                if let Ok(state) = load_state(host, sid).await {
                    if state.mode == ExecutionMode::Plan {
                        let mut reminders = env
                            .payload
                            .get("runtime_reminders")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        reminders.push(json!(
                            "PLAN MODE ACTIVE: Read-only exploration only. Do not execute mutating tools; call submit_plan when ready."
                        ));
                        env.payload["runtime_reminders"] = Value::Array(reminders);
                    }
                }
            }
            return Ok(env.payload);
        }

        if topic == TOPIC_TOOLS_PIPELINE {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mutating = env
                .payload
                .get("mutating")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !sid.is_empty() && mutating {
                if let Ok(state) = load_state(host, sid).await {
                    if state.mode == ExecutionMode::Plan {
                        return Ok(json!({
                            "short_circuit": true,
                            "result": {
                                "denied": true,
                                "reason": "Plan Mode blocks mutating tools until the plan is approved."
                            }
                        }));
                    }
                }
            }
            return Ok(env.payload);
        }

        if topic == TOPIC_AGENT_SESSION_DELETED {
            if env.source_plugin == AGENT_RUNTIME_PLUGIN_ID {
                if let Some(sid) = env
                    .payload
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let _ = host.storage_delete(&plan_key(sid)).await;
                    let _ = host.storage_delete(&todo_key(sid)).await;
                }
            }
            return Ok(Value::Null);
        }

        if topic == TOPIC_PLAN_MODE_GET {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let state = load_state(host, sid).await?;
            return Ok(json!({ "session_id": sid, "mode": state.mode.as_str() }));
        }

        if topic == TOPIC_PLAN_MODE_SET {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let raw_mode = env
                .payload
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("execute");
            let mode = ExecutionMode::parse(raw_mode)
                .ok_or_else(|| PluginError::new("invalid_mode", "expected execute or plan"))?;
            let mut state = load_state(host, sid).await?;
            state.mode = mode;
            state.updated_at_ms = host.clock_now_ms().await?;
            save_state(host, &state).await?;
            let _ = host
                .events_publish(
                    TOPIC_PLAN_UPDATED,
                    json!({ "session_id": sid, "mode": mode.as_str() }),
                )
                .await;
            return Ok(json!({ "session_id": sid, "mode": mode.as_str() }));
        }

        if topic == TOPIC_PLAN_GET {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let state = load_state(host, sid).await?;
            return Ok(
                json!({ "session_id": sid, "mode": state.mode.as_str(), "plan": state.plan }),
            );
        }

        if topic == tool_invoke_topic(SUBMIT_PLAN_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let args = env
                .payload
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Implementation Plan")
                .to_string();
            let content = args
                .get("content_markdown")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let now_ms = host.clock_now_ms().await?;
            let mut state = load_state(host, sid).await?;
            let next_ver = state.plan.as_ref().map(|p| p.version + 1).unwrap_or(1);
            let doc = PlanDocument {
                session_id: sid.to_string(),
                version: next_ver,
                title,
                content_markdown: content,
                status: PlanStatus::PendingApproval,
                updated_at_ms: now_ms,
            };
            state.plan = Some(doc.clone());
            state.updated_at_ms = now_ms;
            save_state(host, &state).await?;
            let _ = host
                .events_publish(
                    TOPIC_PLAN_UPDATED,
                    json!({ "session_id": sid, "plan": doc }),
                )
                .await;
            return Ok(json!({ "output": serde_json::to_string(&doc).unwrap_or_default() }));
        }

        if topic == tool_invoke_topic(TODO_READ_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let todos = load_todos(host, sid).await?;
            return Ok(json!({ "output": serde_json::to_string(&todos).unwrap_or_default() }));
        }

        if topic == tool_invoke_topic(TODO_WRITE_TOOL) {
            let sid = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("default");
            let args = env
                .payload
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let todos: Vec<TodoItem> =
                serde_json::from_value(args.get("todos").cloned().unwrap_or_else(|| json!([])))
                    .map_err(|e| PluginError::new("invalid_args", e.to_string()))?;
            let val = serde_json::to_value(&todos)
                .map_err(|e| PluginError::new("storage_encode", e.to_string()))?;
            host.storage_set(&todo_key(sid), val).await?;
            return Ok(json!({ "output": serde_json::to_string(&todos).unwrap_or_default() }));
        }

        Ok(Value::Null)
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        let sid = req.path_params.get("id").map(String::as_str).unwrap_or("");
        if let Err(err) = authorize(host, sid).await {
            return Ok(err_json(403, &err.message));
        }

        match (req.method.as_str(), req.relative_path.as_str()) {
            ("GET", p) if p.ends_with("/mode") => {
                let state = load_state(host, sid).await?;
                ok_json(&json!({ "session_id": sid, "mode": state.mode.as_str() }))
            }
            ("PUT", p) if p.ends_with("/mode") => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                let Some(mode) = body
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(ExecutionMode::parse)
                else {
                    return Ok(err_json(400, "invalid mode"));
                };
                let mut state = load_state(host, sid).await?;
                state.mode = mode;
                state.updated_at_ms = host.clock_now_ms().await?;
                save_state(host, &state).await?;
                let _ = host
                    .events_publish(
                        TOPIC_PLAN_UPDATED,
                        json!({ "session_id": sid, "mode": mode.as_str() }),
                    )
                    .await;
                ok_json(&json!({ "session_id": sid, "mode": mode.as_str() }))
            }
            ("GET", p) if p.ends_with("/plan") => {
                let state = load_state(host, sid).await?;
                ok_json(
                    &json!({ "session_id": sid, "mode": state.mode.as_str(), "plan": state.plan }),
                )
            }
            ("POST", p) if p.ends_with("/plan/approve") => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
                let approved = body
                    .get("approved")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let feedback = body.get("feedback").and_then(Value::as_str).unwrap_or("");
                let now_ms = host.clock_now_ms().await?;
                let mut state = load_state(host, sid).await?;
                if let Some(plan) = state.plan.as_mut() {
                    plan.status = if approved {
                        PlanStatus::Approved
                    } else {
                        PlanStatus::Rejected
                    };
                    plan.updated_at_ms = now_ms;
                }
                if approved {
                    state.mode = ExecutionMode::Execute;
                }
                state.updated_at_ms = now_ms;
                save_state(host, &state).await?;
                let _ = host
                    .events_publish(
                        TOPIC_PLAN_APPROVED,
                        json!({ "session_id": sid, "approved": approved, "feedback": feedback }),
                    )
                    .await;
                if approved {
                    let msg = if feedback.is_empty() {
                        "Plan approved. Proceed with execution.".to_string()
                    } else {
                        format!("Plan approved with note: {feedback}")
                    };
                    let _ = host
                        .events_request(
                            TOPIC_AGENT_CMD_SEND,
                            json!({ "session_id": sid, "content": msg }),
                        )
                        .await;
                }
                ok_json(&json!({
                    "session_id": sid,
                    "approved": approved,
                    "mode": state.mode.as_str(),
                    "plan": state.plan
                }))
            }
            ("GET", p) if p.ends_with("/todos") => {
                let todos = load_todos(host, sid).await?;
                ok_json(&todos)
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }
}
