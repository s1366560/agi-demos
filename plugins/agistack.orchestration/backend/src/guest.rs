//! Portable `wasm32-unknown-unknown` guest for `agistack.orchestration`.
//! Stores session goals, background jobs, and schedules in scoped KV storage
//! (`storage:kv:self`) and enforces session authorization via `agent.command.authorize`.

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_SESSION_DELETED,
    TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const PLUGIN_ID: &str = "agistack.orchestration";
const SCHEDULES_KEY: &str = "schedules:v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuestGoal {
    title: String,
    #[serde(default)]
    acceptance_criteria: Vec<String>,
    updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuestSchedule {
    id: String,
    scope_id: String,
    owner_tenant_id: String,
    name: String,
    prompt: String,
    spec: Value,
    enabled: bool,
    created_at_ms: i64,
}

fn goal_key(sid: &str) -> String {
    format!("goal:{sid}")
}

fn jobs_key(sid: &str) -> String {
    format!("jobs:{sid}")
}

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

async fn load_schedules(host: &GuestHostApi) -> Vec<GuestSchedule> {
    host.storage_get(SCHEDULES_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value::<Vec<GuestSchedule>>(v).ok())
        .unwrap_or_default()
}

async fn save_schedules(host: &GuestHostApi, items: &[GuestSchedule]) -> Result<(), PluginError> {
    let val =
        serde_json::to_value(items).map_err(|e| PluginError::new("encoding", e.to_string()))?;
    host.storage_set(SCHEDULES_KEY, val).await
}

async fn authorize_session(host: &GuestHostApi, sid: &str) -> Result<(), PluginError> {
    if sid.trim().is_empty() {
        return Err(PluginError::new("bad_request", "session_id is required"));
    }
    host.events_request(
        TOPIC_AGENT_CMD_AUTHORIZE,
        json!({ "session_id": sid, "create_if_missing": false }),
    )
    .await
    .map(|_| ())
}

fn tool_definitions_json() -> Vec<Value> {
    vec![
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "goal_set",
            "description": "Set or update the active session goal and acceptance criteria.",
            "input_schema": {
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string", "minLength": 1 },
                    "acceptance_criteria": { "type": "array", "items": { "type": "string" } }
                }
            },
            "read_only": false,
            "mutating": true,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "goal_get",
            "description": "Read the active session goal and acceptance criteria.",
            "input_schema": { "type": "object", "properties": {} },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "jobs_list",
            "description": "List tracked background jobs for the current session.",
            "input_schema": { "type": "object", "properties": {} },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "schedule_create",
            "description": "Create a civil-time recurring or one-shot schedule.",
            "input_schema": {
                "type": "object",
                "required": ["name", "prompt", "spec"],
                "properties": {
                    "name": { "type": "string", "minLength": 1 },
                    "prompt": { "type": "string", "minLength": 1 },
                    "spec": { "type": "object" },
                    "scope_id": { "type": "string" }
                }
            },
            "read_only": false,
            "mutating": true,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "schedule_list",
            "description": "List active schedules visible to the current session.",
            "input_schema": { "type": "object", "properties": {} },
            "read_only": true,
            "mutating": false,
            "elevated": false
        }),
        json!({
            "plugin_id": PLUGIN_ID,
            "name": "schedule_cancel",
            "description": "Cancel a schedule by id.",
            "input_schema": {
                "type": "object",
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            },
            "read_only": false,
            "mutating": true,
            "elevated": false
        }),
    ]
}

#[agistack_plugin(OrchestrationGuestFactory)]
#[derive(Default)]
pub struct OrchestrationGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for OrchestrationGuest {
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
            ("GET", "/schedules") => {
                let scope_filter = req.query.get("session_id").map(String::as_str);
                let items: Vec<GuestSchedule> = load_schedules(host)
                    .await
                    .into_iter()
                    .filter(|s| scope_filter.is_none_or(|sid| s.scope_id == sid))
                    .collect();
                json_resp(200, &json!(items))
            }
            ("POST", "/schedules") => {
                let body: Value = serde_json::from_slice(&req.body)
                    .map_err(|e| PluginError::new("bad_request", format!("invalid JSON: {e}")))?;
                let name = body
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let prompt = body
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if name.is_empty() || prompt.is_empty() {
                    return json_resp(400, &json!({ "error": "name and prompt are required" }));
                }
                let now = host.clock_now_ms().await.unwrap_or(0);
                let scope_id = body
                    .get("scope_id")
                    .or_else(|| body.get("session_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string();
                let mut items = load_schedules(host).await;
                let item = GuestSchedule {
                    id: format!("sched-{now}-{}", items.len() + 1),
                    scope_id,
                    owner_tenant_id: "default".into(),
                    name,
                    prompt,
                    spec: body.get("spec").cloned().unwrap_or_else(|| json!({})),
                    enabled: true,
                    created_at_ms: now,
                };
                items.push(item.clone());
                save_schedules(host, &items).await?;
                json_resp(200, &json!(item))
            }
            ("DELETE", p) if p.starts_with("/schedules/") => {
                let id = p.trim_start_matches("/schedules/");
                let mut items = load_schedules(host).await;
                let before = items.len();
                items.retain(|s| s.id != id);
                if items.len() == before {
                    return json_resp(
                        404,
                        &json!({ "error": format!("schedule '{id}' not found") }),
                    );
                }
                save_schedules(host, &items).await?;
                json_resp(200, &json!({ "id": id, "cancelled": true }))
            }
            ("GET", "/jobs") => {
                let sid = req
                    .query
                    .get("session_id")
                    .map(String::as_str)
                    .unwrap_or("default");
                if let Err(e) = authorize_session(host, sid).await {
                    return json_resp(403, &json!({ "error": e.message }));
                }
                let jobs = host
                    .storage_get(&jobs_key(sid))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| json!([]));
                json_resp(200, &jobs)
            }
            ("GET", p) if p.starts_with("/goals/") => {
                let sid = p.trim_start_matches("/goals/");
                if let Err(e) = authorize_session(host, sid).await {
                    return json_resp(403, &json!({ "error": e.message }));
                }
                let goal = host
                    .storage_get(&goal_key(sid))
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(Value::Null);
                json_resp(200, &goal)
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

        if env.topic == TOPIC_PROMPT_ASSEMBLE {
            if env.payload.get("phase").and_then(Value::as_str) == Some("runtime_reminder") {
                let sid = env
                    .payload
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !sid.is_empty() {
                    if let Ok(Some(val)) = host.storage_get(&goal_key(sid)).await {
                        if let Ok(goal) = serde_json::from_value::<GuestGoal>(val) {
                            let mut sections = env
                                .payload
                                .get("sections")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            sections.push(Value::String(format!(
                                "Active Goal: {}\nAcceptance Criteria: {}",
                                goal.title,
                                goal.acceptance_criteria.join("; ")
                            )));
                            env.payload["sections"] = Value::Array(sections);
                        }
                    }
                }
            }
            return Ok(env.payload);
        }

        if env.topic == TOPIC_AGENT_SESSION_DELETED {
            if let Some(sid) = env
                .payload
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = host.storage_delete(&goal_key(sid)).await;
                let _ = host.storage_delete(&jobs_key(sid)).await;
                let mut items = load_schedules(host).await;
                let before = items.len();
                items.retain(|s| s.scope_id != sid);
                if items.len() != before {
                    let _ = save_schedules(host, &items).await;
                }
            }
            return Ok(Value::Null);
        }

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

        if env.topic == tool_invoke_topic("goal_set") {
            authorize_session(host, sid).await?;
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PluginError::new("bad_request", "missing title"))?
                .to_string();
            let acceptance_criteria = args
                .get("acceptance_criteria")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let goal = GuestGoal {
                title,
                acceptance_criteria,
                updated_at_ms: host.clock_now_ms().await.unwrap_or(0),
            };
            host.storage_set(&goal_key(sid), json!(goal)).await?;
            return Ok(json!({ "output": serde_json::to_string(&goal).unwrap_or_default() }));
        }

        if env.topic == tool_invoke_topic("goal_get") {
            authorize_session(host, sid).await?;
            let goal = host
                .storage_get(&goal_key(sid))
                .await
                .ok()
                .flatten()
                .unwrap_or(Value::Null);
            return Ok(json!({ "output": serde_json::to_string(&goal).unwrap_or_default() }));
        }

        if env.topic == tool_invoke_topic("jobs_list") {
            authorize_session(host, sid).await?;
            let jobs = host
                .storage_get(&jobs_key(sid))
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| json!([]));
            return Ok(json!({ "output": serde_json::to_string(&jobs).unwrap_or_default() }));
        }

        if env.topic == tool_invoke_topic("schedule_create") {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PluginError::new("bad_request", "missing name"))?
                .to_string();
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PluginError::new("bad_request", "missing prompt"))?
                .to_string();
            let scope_id = args
                .get("scope_id")
                .and_then(Value::as_str)
                .unwrap_or(sid)
                .to_string();
            let now = host.clock_now_ms().await.unwrap_or(0);
            let mut items = load_schedules(host).await;
            let item = GuestSchedule {
                id: format!("sched-{now}-{}", items.len() + 1),
                scope_id,
                owner_tenant_id: env.tenant_id.clone(),
                name,
                prompt,
                spec: args.get("spec").cloned().unwrap_or_else(|| json!({})),
                enabled: true,
                created_at_ms: now,
            };
            items.push(item.clone());
            save_schedules(host, &items).await?;
            return Ok(json!({ "output": serde_json::to_string(&item).unwrap_or_default() }));
        }

        if env.topic == tool_invoke_topic("schedule_list") {
            authorize_session(host, sid).await?;
            let items: Vec<GuestSchedule> = load_schedules(host)
                .await
                .into_iter()
                .filter(|s| s.scope_id == sid || s.owner_tenant_id == env.tenant_id)
                .collect();
            return Ok(json!({ "output": serde_json::to_string(&items).unwrap_or_default() }));
        }

        if env.topic == tool_invoke_topic("schedule_cancel") {
            authorize_session(host, sid).await?;
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PluginError::new("bad_request", "missing id"))?;
            let mut items = load_schedules(host).await;
            let before = items.len();
            items.retain(|s| s.id != id);
            if items.len() == before {
                return Err(PluginError::new(
                    "not_found",
                    format!("schedule '{id}' not found"),
                ));
            }
            save_schedules(host, &items).await?;
            return Ok(json!({ "output": json!({ "id": id, "cancelled": true }).to_string() }));
        }

        Ok(Value::Null)
    }
}
