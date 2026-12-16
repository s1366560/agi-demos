//! Portable `wasm32-unknown-unknown` guest for `agistack.workflows`.
//! Discovers YAML workflows through `host.fs.catalog`, persists registered
//! workflows and mounted plugin directories in KV, and executes workflow steps
//! over `HostEventBus` (`agent.command.send_message` and `tools.invoke.run_code`).

use std::collections::BTreeMap;

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND,
};
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use agistack_workflows_contracts::{
    RunWorkflowRequest, WorkflowRunDto, WorkflowStepOutcome, TOPIC_WORKFLOWS_MOUNT_DIR,
    TOPIC_WORKFLOWS_UNMOUNT_DIR,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const TOPIC_HOST_FS_CATALOG: &str = "host.fs.catalog";
const KEY_MOUNTED_DIRS: &str = "mounted_workflows:v1";
const KEY_REGISTERED: &str = "registered_workflows:v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GuestWorkflowDefinition {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    steps: Vec<GuestWorkflowStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum GuestWorkflowStep {
    Agent {
        id: String,
        prompt: String,
        #[serde(default)]
        preset_id: Option<String>,
    },
    Ptc {
        id: String,
        source: String,
        #[serde(default)]
        allowed_tools: Vec<String>,
    },
    ApprovalGate {
        id: String,
        prompt: String,
    },
    Parallel {
        id: String,
        steps: Vec<GuestWorkflowStep>,
    },
}

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

async fn load_string_map(host: &GuestHostApi, key: &str) -> BTreeMap<String, String> {
    host.storage_get(key)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

async fn load_registered(host: &GuestHostApi) -> BTreeMap<String, GuestWorkflowDefinition> {
    host.storage_get(KEY_REGISTERED)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

async fn active_roots(host: &GuestHostApi) -> Vec<String> {
    if let Ok(snap) = host.events_request("workspace.snapshot", json!({})).await {
        if let Some(arr) = snap.get("roots").and_then(Value::as_array) {
            let roots: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if !roots.is_empty() {
                return roots;
            }
        }
    }
    if let Ok(def) = host
        .events_request(TOPIC_HOST_FS_CATALOG, json!({ "action": "default_root" }))
        .await
    {
        if let Some(root) = def
            .get("root")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return vec![root.to_string()];
        }
    }
    Vec::new()
}

async fn discover_all_workflows(host: &GuestHostApi) -> Vec<GuestWorkflowDefinition> {
    let mut by_id: BTreeMap<String, GuestWorkflowDefinition> = load_registered(host).await;
    let mut roots = active_roots(host).await;
    let mounted = load_string_map(host, KEY_MOUNTED_DIRS).await;
    for dir in mounted.values() {
        if !roots.contains(dir) {
            roots.push(dir.clone());
        }
    }
    if let Ok(listed) = host
        .events_request(
            TOPIC_HOST_FS_CATALOG,
            json!({
                "action": "list_files",
                "roots": roots,
                "max_depth": 3,
                "extensions": ["yaml", "yml"]
            }),
        )
        .await
    {
        for item in listed
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let root = item.get("root").and_then(Value::as_str).unwrap_or("");
            let rel = item.get("rel_path").and_then(Value::as_str).unwrap_or("");
            let is_wf =
                rel.starts_with(".agistack/workflows/") || mounted.values().any(|d| d == root);
            if !is_wf {
                continue;
            }
            if let Ok(read) = host
                .events_request(
                    TOPIC_HOST_FS_CATALOG,
                    json!({ "action": "read_file", "root": root, "rel_path": rel, "max_bytes": 65536 }),
                )
                .await
            {
                if let Some(raw) = read.get("content").and_then(Value::as_str) {
                    if let Ok(def) = serde_yaml::from_str::<GuestWorkflowDefinition>(raw) {
                        by_id.entry(def.id.clone()).or_insert(def);
                    }
                }
            }
        }
    }
    by_id.into_values().collect()
}

async fn run_step(
    host: &GuestHostApi,
    session_id: &str,
    step: &GuestWorkflowStep,
    now_ms: i64,
) -> WorkflowStepOutcome {
    match step {
        GuestWorkflowStep::Agent {
            id,
            prompt,
            preset_id,
        } => match host
            .events_request(
                TOPIC_AGENT_CMD_SEND,
                json!({
                    "session_id": session_id,
                    "message": prompt,
                    "preset_id": preset_id,
                }),
            )
            .await
        {
            Ok(res) => WorkflowStepOutcome {
                step_id: id.clone(),
                kind: "agent".into(),
                status: "completed".into(),
                output: res
                    .get("final_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
            Err(e) => WorkflowStepOutcome {
                step_id: id.clone(),
                kind: "agent".into(),
                status: "failed".into(),
                output: e.message,
            },
        },
        GuestWorkflowStep::Ptc {
            id,
            source,
            allowed_tools,
        } => {
            let topic = tool_invoke_topic("run_code");
            match host
                .events_request(
                    &topic,
                    json!({
                        "session_id": session_id,
                        "arguments": {
                            "program_id": format!("wf-{id}"),
                            "source": source,
                            "allowed_tools": allowed_tools,
                        }
                    }),
                )
                .await
            {
                Ok(res) => WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "ptc".into(),
                    status: "completed".into(),
                    output: res
                        .get("output")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                },
                Err(e) => WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "ptc".into(),
                    status: "failed".into(),
                    output: e.message,
                },
            }
        }
        GuestWorkflowStep::ApprovalGate { id, prompt } => WorkflowStepOutcome {
            step_id: id.clone(),
            kind: "approval_gate".into(),
            status: "waiting_approval".into(),
            output: format!("wf-gate-{id}-{now_ms}: {prompt}"),
        },
        GuestWorkflowStep::Parallel { id, steps } => {
            let mut outputs = Vec::new();
            let mut failed = false;
            for sub in steps {
                let outcome = Box::pin(run_step(host, session_id, sub, now_ms)).await;
                if outcome.status == "failed" {
                    failed = true;
                }
                outputs.push(format!("[{}] {}", outcome.step_id, outcome.output));
            }
            WorkflowStepOutcome {
                step_id: id.clone(),
                kind: "parallel".into(),
                status: if failed { "failed" } else { "completed" }.into(),
                output: outputs.join("\n"),
            }
        }
    }
}

#[agistack_plugin(WorkflowsGuestFactory)]
#[derive(Default)]
pub struct WorkflowsGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for WorkflowsGuest {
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
            ("GET", "/workflows") => {
                let defs = discover_all_workflows(host).await;
                json_resp(200, &json!(defs))
            }
            ("POST", "/workflows") => {
                let def: GuestWorkflowDefinition =
                    serde_json::from_slice(&req.body).map_err(|e| {
                        PluginError::new("bad_request", format!("invalid workflow: {e}"))
                    })?;
                let mut reg = load_registered(host).await;
                reg.insert(def.id.clone(), def.clone());
                host.storage_set(KEY_REGISTERED, json!(reg)).await?;
                json_resp(200, &json!(def))
            }
            ("POST", p) if p.starts_with("/workflows/") && p.ends_with("/run") => {
                let id = p.trim_start_matches("/workflows/").trim_end_matches("/run");
                let body: RunWorkflowRequest = if req.body.is_empty() {
                    RunWorkflowRequest::default()
                } else {
                    serde_json::from_slice(&req.body).map_err(|e| {
                        PluginError::new("bad_request", format!("invalid body: {e}"))
                    })?
                };
                let defs = discover_all_workflows(host).await;
                let Some(def) = defs.into_iter().find(|w| w.id == id) else {
                    return json_resp(
                        404,
                        &json!({ "error": format!("workflow '{id}' not found") }),
                    );
                };
                let now = host.clock_now_ms().await.unwrap_or(0);
                let create_if_missing = body.session_id.is_none();
                let sid = body.session_id.unwrap_or_else(|| format!("wf-{id}-{now}"));
                if let Err(e) = host
                    .events_request(
                        TOPIC_AGENT_CMD_AUTHORIZE,
                        json!({ "session_id": sid, "create_if_missing": create_if_missing }),
                    )
                    .await
                {
                    return json_resp(403, &json!({ "error": e.message }));
                }
                let mut outcomes = Vec::new();
                let mut status = "completed".to_string();
                for step in &def.steps {
                    let out = run_step(host, &sid, step, now).await;
                    let step_status = out.status.clone();
                    outcomes.push(out);
                    if step_status == "waiting_approval" || step_status == "failed" {
                        status = step_status;
                        break;
                    }
                }
                let result = WorkflowRunDto {
                    run_id: format!("run-{id}-{now}"),
                    workflow_id: def.id,
                    session_id: sid,
                    status,
                    steps: outcomes,
                };
                json_resp(200, &json!(result))
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        if env.topic == TOPIC_WORKFLOWS_MOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin)
                .to_string();
            let dir = env
                .payload
                .get("dir")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::new("bad_request", "missing dir"))?
                .to_string();
            let mut map = load_string_map(host, KEY_MOUNTED_DIRS).await;
            map.insert(pid, dir);
            host.storage_set(KEY_MOUNTED_DIRS, json!(map)).await?;
            return Ok(json!({ "mounted": true }));
        }
        if env.topic == TOPIC_WORKFLOWS_UNMOUNT_DIR {
            let pid = env
                .payload
                .get("plugin_id")
                .and_then(Value::as_str)
                .unwrap_or(&env.source_plugin);
            let mut map = load_string_map(host, KEY_MOUNTED_DIRS).await;
            map.remove(pid);
            host.storage_set(KEY_MOUNTED_DIRS, json!(map)).await?;
            return Ok(json!({ "unmounted": true }));
        }
        Ok(Value::Null)
    }
}
