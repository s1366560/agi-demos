//! Zero-privilege `agistack.plan-todo` plugin:
//! Self-contained Plan Mode, Todo tracking, PlanModePolicy (`tools.pipeline`
//! waterfall interceptor), prompt reminders (`prompt.assemble`), tools
//! (`submit_plan`, `todo_read`, `todo_write`), settings, and isolated routes
//! `/api/v1/p/agistack.plan-todo/*`.

use std::sync::Arc;

use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_SEND, TOPIC_PLAN_APPROVED, TOPIC_PLAN_UPDATED,
    TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use agistack_harness::{
    ExecutionMode, PlanService, PlanTodoTools, StatePersistencePort, TodoService, SUBMIT_PLAN_TOOL,
    TODO_READ_TOOL, TODO_WRITE_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventPublishSpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiRenderer,
    PluginUiSlotSpec, RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const PLUGIN_ID: &str = "agistack.plan-todo";

const PLAN_BLOCKED_TOOLS: &[&str] = &[
    "write",
    "edit",
    "patch",
    "bash",
    "run_code",
    "worktree",
    "memory_store",
    "memory_save",
    "graph_upsert",
    "plugin_manager",
];

const PLAN_ALLOWED_EXTERNAL_READ_TOOLS: &[&str] = &[
    "browser_list_tabs",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console_logs",
    "browser_read",
    "computer_observe",
    "computer_screenshot",
    "computer_list_windows",
    "computer_status",
];

fn is_plan_blocked_tool(tool: &str) -> bool {
    if PLAN_BLOCKED_TOOLS.contains(&tool) {
        return true;
    }
    if let Some(stripped) = tool.strip_prefix("mcp__") {
        let bare = stripped
            .split_once("__")
            .map(|(_, t)| t)
            .unwrap_or(stripped);
        return !PLAN_ALLOWED_EXTERNAL_READ_TOOLS.contains(&bare);
    }
    (tool.starts_with("browser_") || tool.starts_with("computer_"))
        && !PLAN_ALLOWED_EXTERNAL_READ_TOOLS.contains(&tool)
}

pub struct PlanTodoPlugin {
    plans: PlanService,
    todos: TodoService,
}

impl PlanTodoPlugin {
    pub fn new(persistence: Option<Arc<dyn StatePersistencePort>>) -> Self {
        let plans = PlanService::new();
        let todos = TodoService::new();
        if let Some(store) = persistence {
            let _ = plans.attach_persistence(Arc::clone(&store));
            let _ = todos.attach_persistence(store);
        }
        Self { plans, todos }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PLUGIN_ID,
            "Plan Mode & Todo Checklist",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Structured execution planning, plan approval workflow, todo tracking, and Plan Mode tool policy."
                .into();
        m.category = "workflow".into();
        m.provides = vec![
            "capability:plan-mode".into(),
            format!("tool:{SUBMIT_PLAN_TOOL}"),
            format!("tool:{TODO_READ_TOOL}"),
            format!("tool:{TODO_WRITE_TOOL}"),
        ];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_PROMPT_ASSEMBLE}"),
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:intercept:{TOPIC_TOOLS_PIPELINE}"),
            format!("event:handle:{}", tool_invoke_topic(SUBMIT_PLAN_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(TODO_READ_TOOL)),
            format!("event:handle:{}", tool_invoke_topic(TODO_WRITE_TOOL)),
            format!("event:publish:{TOPIC_PLAN_UPDATED}"),
            format!("event:publish:{TOPIC_PLAN_APPROVED}"),
            format!("event:request:{TOPIC_AGENT_CMD_SEND}"),
            "route:register:/sessions/*".into(),
            "ui:slot:composer.toolbar".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:read"),
                description: "Read session execution mode, plan, and todos".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:write"),
                description: "Change session execution mode or approve/reject plans".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.publishes = vec![
            EventPublishSpec {
                topic: TOPIC_PLAN_UPDATED.into(),
                description: "Emitted when a session plan or mode changes".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                topic: TOPIC_PLAN_APPROVED.into(),
                description: "Emitted when a user approves or rejects a submitted plan".into(),
                payload_schema: None,
            },
        ];
        m.events.intercepts = vec![
            EventInterceptSpec {
                topic: TOPIC_PROMPT_ASSEMBLE.into(),
                priority: 25,
                description: "Inject active Plan Mode instructions into runtime reminders".into(),
            },
            EventInterceptSpec {
                topic: TOPIC_TOOLS_CATALOG.into(),
                priority: 25,
                description: "Advertise submit_plan, todo_read, and todo_write tools".into(),
            },
            EventInterceptSpec {
                topic: TOPIC_TOOLS_PIPELINE.into(),
                priority: 10,
                description: "Block mutating tools while session is in Plan Mode".into(),
            },
        ];
        for t in [SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL] {
            m.events.handles.push(EventHandleSpec {
                topic: tool_invoke_topic(t),
                description: format!("Execute {t}"),
                input_schema: None,
                output_schema: None,
            });
        }
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/sessions/{id}/mode".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "Get session execution mode (execute|plan)".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "PUT".into(),
                path: "/sessions/{id}/mode".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:write")),
                description: "Set session execution mode (execute|plan)".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/sessions/{id}/plan".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "Read current plan document for session".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/sessions/{id}/plan/approve".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:write")),
                description: "Approve or reject plan and resume execution via Host Event Bus"
                    .into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/sessions/{id}/todos".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "List todos for session".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "auto_enter_plan_mode": {
                    "type": "boolean",
                    "title": "Auto Enter Plan Mode"
                }
            }
        }));
        m.settings.defaults = json!({ "auto_enter_plan_mode": false });
        m.settings.ui_schema = json!({
            "auto_enter_plan_mode": {
                "label": "Auto Enter Plan Mode",
                "widget": "toggle",
                "help": "Start new sessions in read-only planning mode."
            }
        });
        m.ui.slots.push(PluginUiSlotSpec {
            slot: "composer.toolbar".into(),
            id: "plan-mode-badge".into(),
            title: "Plan Mode".into(),
            description: "Plan & Todo checklist active".into(),
            order: 10,
            badge: Some("Plan".into()),
            renderer: PluginUiRenderer::Declarative,
            action_view: None,
            action_event: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PlanTodoPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // 1. Advertise tools via `tools.catalog`.
        let sample = PlanTodoTools::new("__schema__", self.plans.clone(), self.todos.clone());
        let defs: Vec<Value> = sample
            .tool_definitions()
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                json!({
                    "plugin_id": PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": d.name == TODO_READ_TOOL,
                    "mutating": false,
                    "elevated": false,
                })
            })
            .collect();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            25,
            Arc::new(move |mut env, next| {
                let extra = defs.clone();
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    arr.extend(extra);
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;

        // 2. Handle tool invocations (`submit_plan`, `todo_read`, `todo_write`).
        for tool_name in [SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL] {
            let plans = self.plans.clone();
            let todos = self.todos.clone();
            let tname = tool_name.to_string();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let plans_c = plans.clone();
                    let todos_c = todos.clone();
                    let name = tname.clone();
                    Box::pin(async move {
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
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let th = PlanTodoTools::new(sid, plans_c, todos_c);
                        let out = th
                            .call(&name, &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        // 3. Intercept `tools.pipeline` to enforce Plan Mode read-only guard!
        {
            let plans = self.plans.clone();
            host.events_intercept(
                TOPIC_TOOLS_PIPELINE,
                10,
                Arc::new(move |mut env, next| {
                    let plans_c = plans.clone();
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tool = env
                            .payload
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if plans_c.mode(sid) == ExecutionMode::Plan && is_plan_blocked_tool(tool) {
                            env.payload["denied_reason"] = Value::String(format!(
                                "PLAN_MODE_ACTIVE: tool '{tool}' is blocked in Plan Mode. Call `submit_plan` for approval first."
                            ));
                            return Ok(env.payload);
                        }
                        next(env).await
                    })
                }),
            )?;
        }

        // 4. Intercept `prompt.assemble` to inject active Plan Mode reminder.
        {
            let plans = self.plans.clone();
            host.events_intercept(
                TOPIC_PROMPT_ASSEMBLE,
                25,
                Arc::new(move |mut env, next| {
                    let plans_c = plans.clone();
                    Box::pin(async move {
                        if env.payload.get("phase").and_then(Value::as_str)
                            == Some("runtime_reminder")
                        {
                            let sid = env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if plans_c.mode(sid) == ExecutionMode::Plan {
                                let mut sections = env
                                    .payload
                                    .get("sections")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                sections.push(Value::String(
                                    "Execution Mode: PLAN MODE (read-only). Analyze the codebase and call `submit_plan` when ready for user approval.".into(),
                                ));
                                env.payload["sections"] = Value::Array(sections);
                            }
                        }
                        next(env).await
                    })
                }),
            )?;
        }

        // 5. Register isolated HTTP routes under `/api/v1/p/agistack.plan-todo/*`.
        {
            let plans = self.plans.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/mode",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        PluginHttpResponse::ok_json(&json!({ "mode": plans_c.mode(sid).as_str() }))
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "PUT",
                "/sessions/{id}/mode",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("default").to_string();
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let mode_raw = body.get("mode").and_then(Value::as_str).unwrap_or("");
                        let Some(parsed) = ExecutionMode::parse(mode_raw) else {
                            return PluginHttpResponse::error(
                                400,
                                format!("invalid mode '{mode_raw}', expected 'execute' or 'plan'"),
                            );
                        };
                        plans_c.set_mode(&sid, parsed);
                        let _ = h
                            .events_publish(
                                &req.principal,
                                TOPIC_PLAN_UPDATED,
                                json!({ "session_id": sid, "mode": parsed.as_str() }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&json!({ "mode": parsed.as_str() }))
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/plan",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        PluginHttpResponse::ok_json(&plans_c.get_plan(sid))
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "POST",
                "/sessions/{id}/plan/approve",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("default").to_string();
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let approve = body
                            .get("approve")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        let feedback = body.get("feedback").and_then(Value::as_str);
                        let doc = match plans_c.settle_plan(&sid, approve) {
                            Some(d) => d,
                            None => {
                                return PluginHttpResponse::error(
                                    400,
                                    format!("no submitted plan for session '{sid}'"),
                                )
                            }
                        };
                        let _ = h
                            .events_publish(
                                &req.principal,
                                TOPIC_PLAN_APPROVED,
                                json!({ "session_id": sid, "approved": approve, "plan": doc }),
                            )
                            .await;
                        let resume_prompt = if approve {
                            format!(
                                "Plan approved. Proceed with executing the plan '{}'.",
                                doc.title
                            )
                        } else {
                            format!(
                                "Plan was rejected with feedback: {}. Revise the plan and resubmit.",
                                feedback.unwrap_or("please revise")
                            )
                        };
                        let turn = h
                            .events_request(
                                &req.principal,
                                TOPIC_AGENT_CMD_SEND,
                                json!({ "session_id": sid, "message": resume_prompt }),
                            )
                            .await
                            .unwrap_or_else(|e| json!({ "error": e.to_string() }));
                        PluginHttpResponse::ok_json(&json!({ "plan": doc, "turn": turn }))
                    }
                }),
            )?;
        }
        {
            let todos = self.todos.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/todos",
                route_handler(move |req| {
                    let todos_c = todos.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        PluginHttpResponse::ok_json(&todos_c.list(sid))
                    }
                }),
            )?;
        }

        Ok(())
    }
}

pub struct PlanTodoFactory {
    persistence: Option<Arc<dyn StatePersistencePort>>,
}

impl PlanTodoFactory {
    pub fn new(persistence: Option<Arc<dyn StatePersistencePort>>) -> Self {
        Self { persistence }
    }
}

impl PluginFactory for PlanTodoFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PlanTodoPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PlanTodoPlugin::new(self.persistence.clone()))
    }
}
