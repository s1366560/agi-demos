//! Zero-privilege `agistack.orchestration` plugin:
//! Self-contained Goals, Jobs, Civil-Time Schedules, background scheduler loop
//! bound strictly to `EffectStack` (aborted cleanly on unload!), prompt Goal
//! reminder, tools, isolated routes `/api/v1/p/agistack.orchestration/*`, and
//! self-contained `schedules` UI view declaration.

use std::sync::Arc;
use std::time::Duration;

use agistack_core::ports::{SchedulePort, ToolHost};
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_SEND, TOPIC_PROMPT_ASSEMBLE, TOPIC_SCHEDULE_FIRED,
    TOPIC_TOOLS_CATALOG,
};
use agistack_harness::{
    GoalService, JobsService, OrchestrationTools, SchedulePersistencePort, ScheduleService,
    StatePersistencePort,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventPublishSpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec,
    PluginUiRenderer, PluginUiViewSpec, PrincipalContext, RouteAuthMode, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const PLUGIN_ID: &str = "agistack.orchestration";

const ORCHESTRATION_TOOLS: &[&str] = &[
    "goal_set",
    "goal_get",
    "jobs_list",
    "schedule_create",
    "schedule_list",
    "schedule_cancel",
];

pub struct OrchestrationPlugin {
    goals: GoalService,
    jobs: JobsService,
    schedules: ScheduleService,
}

impl OrchestrationPlugin {
    pub fn new(
        state_store: Option<Arc<dyn StatePersistencePort>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        let goals = GoalService::new();
        if let Some(st) = state_store {
            let _ = goals.attach_persistence(st);
        }
        let schedules = match schedule_store {
            Some(store) => ScheduleService::with_persistence(store).unwrap_or_default(),
            None => ScheduleService::new(),
        };
        Self {
            goals,
            jobs: JobsService::new(),
            schedules,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PLUGIN_ID,
            "Goals, Jobs & Schedules",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Session goals, background job tracking, and DST-safe civil-time recurring schedules."
                .into();
        m.category = "automation".into();
        m.provides = std::iter::once("capability:orchestration".to_string())
            .chain(ORCHESTRATION_TOOLS.iter().map(|t| format!("tool:{t}")))
            .collect();
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_PROMPT_ASSEMBLE}"),
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            format!("event:publish:{TOPIC_SCHEDULE_FIRED}"),
            format!("event:request:{TOPIC_AGENT_CMD_SEND}"),
            "route:register:/schedules*".into(),
            "route:register:/goals*".into(),
            "route:register:/jobs*".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:read"),
                description: "View schedules, jobs, and session goals".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:write"),
                description: "Create or cancel schedules and session goals".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.publishes = vec![EventPublishSpec {
            topic: TOPIC_SCHEDULE_FIRED.into(),
            description: "Emitted whenever a civil-time schedule triggers".into(),
            payload_schema: None,
        }];
        m.events.intercepts = vec![
            EventInterceptSpec {
                topic: TOPIC_PROMPT_ASSEMBLE.into(),
                priority: 30,
                description: "Inject active session Goal into runtime reminders".into(),
            },
            EventInterceptSpec {
                topic: TOPIC_TOOLS_CATALOG.into(),
                priority: 30,
                description: "Advertise goal/job/schedule tools".into(),
            },
        ];
        for t in ORCHESTRATION_TOOLS {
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
                path: "/schedules".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "List scheduled triggers".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/schedules".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:write")),
                description: "Create a civil-time schedule".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "DELETE".into(),
                path: "/schedules/{id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:write")),
                description: "Cancel a schedule".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/jobs".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "List background jobs".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/goals/{session_id}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{PLUGIN_ID}:read")),
                description: "Read active goal for session".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "poll_interval_secs": { "type": "integer", "minimum": 1, "maximum": 300, "title": "Scheduler Tick (seconds)" }
            }
        }));
        m.settings.defaults = json!({ "poll_interval_secs": 1 });
        m.ui.views.push(PluginUiViewSpec {
            id: "schedules".into(),
            title: "Schedules".into(),
            description: "Civil-time recurring schedules and background jobs".into(),
            icon: "calendar-clock".into(),
            nav_group: "workspace".into(),
            order: 60,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-schedules".into(),
            title: "Open Schedules & Jobs".into(),
            keywords: vec![
                "cron".into(),
                "schedule".into(),
                "timer".into(),
                "jobs".into(),
            ],
            view_id: Some(format!("{PLUGIN_ID}:schedules")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for OrchestrationPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // 1. Advertise tools on `tools.catalog`.
        let sample = OrchestrationTools::new(
            "__schema__",
            self.goals.clone(),
            self.jobs.clone(),
            self.schedules.clone(),
        );
        let defs: Vec<Value> = sample
            .tool_definitions()
            .unwrap_or_default()
            .into_iter()
            .map(|d| {
                let ro = matches!(d.name.as_str(), "goal_get" | "jobs_list" | "schedule_list");
                json!({
                    "plugin_id": PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": ro,
                    "mutating": false,
                    "elevated": false,
                })
            })
            .collect();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            30,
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

        // 2. Handle tool invocations via Host Event Bus.
        for tool_name in ORCHESTRATION_TOOLS {
            let goals = self.goals.clone();
            let jobs = self.jobs.clone();
            let schedules = self.schedules.clone();
            let tname = tool_name.to_string();
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let g = goals.clone();
                    let j = jobs.clone();
                    let s = schedules.clone();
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
                        let th = OrchestrationTools::new(sid, g, j, s);
                        let out = th
                            .call(&name, &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        // 3. Intercept `prompt.assemble` to inject active session Goal.
        {
            let goals = self.goals.clone();
            host.events_intercept(
                TOPIC_PROMPT_ASSEMBLE,
                30,
                Arc::new(move |mut env, next| {
                    let g = goals.clone();
                    Box::pin(async move {
                        if env.payload.get("phase").and_then(Value::as_str)
                            == Some("runtime_reminder")
                        {
                            let sid = env
                                .payload
                                .get("session_id")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if let Some(goal) = g.get_goal(sid) {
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
                        next(env).await
                    })
                }),
            )?;
        }

        // 4. Spawn background scheduler loop owned strictly by this plugin's EffectStack!
        {
            let schedules = self.schedules.clone();
            let host_bg = host.clone();
            let interval_secs = host
                .settings_get()
                .get("poll_interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 300);
            let handle = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
                loop {
                    ticker.tick().await;
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let due = schedules.due_schedules(now_ms);
                    for item in due {
                        if schedules.mark_fired(&item.id, now_ms).is_none() {
                            continue;
                        }
                        let principal = PrincipalContext::system();
                        let _ = host_bg
                            .events_publish(
                                &principal,
                                TOPIC_SCHEDULE_FIRED,
                                json!({
                                    "schedule_id": item.id,
                                    "session_id": item.scope_id,
                                    "title": item.title,
                                }),
                            )
                            .await;
                        if !item.prompt.trim().is_empty() {
                            let sid = if item.scope_id.is_empty() {
                                format!("sched-{}", item.id)
                            } else {
                                item.scope_id.clone()
                            };
                            let prompt =
                                format!("[Scheduled Trigger: {}]\n{}", item.title, item.prompt);
                            let _ = host_bg
                                .events_request(
                                    &principal,
                                    TOPIC_AGENT_CMD_SEND,
                                    json!({ "session_id": sid, "message": prompt }),
                                )
                                .await;
                        }
                    }
                }
            });
            host.on_dispose_sync(move || {
                handle.abort();
            });
        }

        // 5. Register isolated HTTP routes `/api/v1/p/agistack.orchestration/*`.
        {
            let schedules = self.schedules.clone();
            host.routes_register(
                "GET",
                "/schedules",
                route_handler(move |req| {
                    let s = schedules.clone();
                    async move {
                        let scope = req.query_param("scope").unwrap_or("default");
                        match s.list_schedules(scope).await {
                            Ok(list) => PluginHttpResponse::ok_json(&list),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let schedules = self.schedules.clone();
            host.routes_register(
                "POST",
                "/schedules",
                route_handler(move |req| {
                    let s = schedules.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let scope = body
                            .get("scope_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&req.principal.tenant_id)
                            .to_string();
                        match s.create_schedule(&scope, body).await {
                            Ok(created) => PluginHttpResponse::ok_json(&created),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let schedules = self.schedules.clone();
            host.routes_register(
                "DELETE",
                "/schedules/{id}",
                route_handler(move |req| {
                    let s = schedules.clone();
                    async move {
                        let id = req.param("id").unwrap_or("");
                        match s.cancel_schedule(&req.principal.tenant_id, id).await {
                            Ok(cancelled) => PluginHttpResponse::ok_json(
                                &json!({ "id": id, "cancelled": cancelled }),
                            ),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let jobs = self.jobs.clone();
            host.routes_register(
                "GET",
                "/jobs",
                route_handler(move |req| {
                    let j = jobs.clone();
                    async move {
                        let sid = req.query_param("session_id").unwrap_or("default");
                        PluginHttpResponse::ok_json(&j.list_for_session(sid))
                    }
                }),
            )?;
        }
        {
            let goals = self.goals.clone();
            host.routes_register(
                "GET",
                "/goals/{session_id}",
                route_handler(move |req| {
                    let g = goals.clone();
                    async move {
                        let sid = req.param("session_id").unwrap_or("default");
                        PluginHttpResponse::ok_json(&g.get_goal(sid))
                    }
                }),
            )?;
        }

        Ok(())
    }
}

pub struct OrchestrationFactory {
    state_store: Option<Arc<dyn StatePersistencePort>>,
    schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
}

impl OrchestrationFactory {
    pub fn new(
        state_store: Option<Arc<dyn StatePersistencePort>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        Self {
            state_store,
            schedule_store,
        }
    }
}

impl PluginFactory for OrchestrationFactory {
    fn manifest(&self) -> PluginManifestV2 {
        OrchestrationPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(OrchestrationPlugin::new(
            self.state_store.clone(),
            self.schedule_store.clone(),
        ))
    }
}
