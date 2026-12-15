//! Zero-privilege `agistack.orchestration` plugin:
//! Self-contained Goals, Jobs, Civil-Time Schedules, background scheduler loop
//! bound strictly to `EffectStack` (aborted cleanly on unload!), prompt Goal
//! reminder, tools, isolated routes `/api/v1/p/agistack.orchestration/*`, and
//! self-contained `schedules` UI view declaration.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_PROMPT_ASSEMBLE, TOPIC_SCHEDULE_FIRED, TOPIC_TOOLS_CATALOG,
};
use agistack_harness::{
    GoalService, JobsService, OrchestrationTools, SchedulePersistencePort, ScheduleService,
    SessionGoal, StatePersistencePort,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventPublishSpec,
    EventSubscribeSpec, PluginDependencySpec, PluginHttpRequest, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer,
    PluginUiViewChrome, PluginUiViewSpec, RouteAuthMode, RuntimeError, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID;
use super::agent_runtime_auth::{authorize_session_via_bus, normalize_tenant_id};
use super::orchestration_schedules::{
    handle_create_schedule, handle_delete_schedule, handle_list_schedules, handle_schedule_tool,
    hydrate_schedule_owners, purge_session_schedules, spawn_scheduler_loop, ScheduleOwnersMap,
};

pub const PLUGIN_ID: &str = "agistack.orchestration";

const ORCHESTRATION_TOOLS: &[&str] = &[
    "goal_set",
    "goal_get",
    "jobs_list",
    "schedule_create",
    "schedule_list",
    "schedule_cancel",
];

#[derive(Clone)]
pub struct OrchestrationPlugin {
    goals: GoalService,
    jobs: JobsService,
    schedules: ScheduleService,
    schedule_owners: ScheduleOwnersMap,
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
        let schedules = schedule_store
            .and_then(|store| ScheduleService::with_persistence(store).ok())
            .unwrap_or_default();
        Self {
            goals,
            jobs: JobsService::new(),
            schedules,
            schedule_owners: Arc::new(Mutex::new(BTreeMap::new())),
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
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:agent-runtime".into(),
            version_range: None,
            optional: false,
        }];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_PROMPT_ASSEMBLE}"),
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.*".into(),
            format!("event:publish:{TOPIC_SCHEDULE_FIRED}"),
            format!("event:subscribe:{TOPIC_AGENT_SESSION_DELETED}"),
            format!("event:request:{TOPIC_AGENT_CMD_AUTHORIZE}"),
            format!("event:request:{TOPIC_AGENT_CMD_SEND}"),
            "storage:kv:self".into(),
            "route:register:/schedules*".into(),
            "route:register:/goals*".into(),
            "route:register:/jobs*".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:read"),
                description: "View schedules, jobs, and session goals".into(),
                default_roles: ["owner", "admin", "member", "viewer"]
                    .map(str::to_string)
                    .to_vec(),
            },
            DeclaredPermission {
                id: format!("{PLUGIN_ID}:write"),
                description: "Create or cancel schedules and session goals".into(),
                default_roles: ["owner", "admin", "member"].map(str::to_string).to_vec(),
            },
        ];
        m.events.publishes = vec![EventPublishSpec {
            client_visible: false,
            mode: None,
            topic: TOPIC_SCHEDULE_FIRED.into(),
            description: "Emitted whenever a civil-time schedule triggers".into(),
            payload_schema: None,
        }];
        m.events.subscribes = vec![EventSubscribeSpec {
            topic: TOPIC_AGENT_SESSION_DELETED.into(),
            description: "Evict session goals, jobs, and scoped schedules on session delete".into(),
        }];
        m.events.intercepts = vec![
            EventInterceptSpec {
                short_circuit: false,
                topic: TOPIC_PROMPT_ASSEMBLE.into(),
                priority: 30,
                description: "Inject active session Goal into runtime reminders".into(),
            },
            EventInterceptSpec {
                short_circuit: false,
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
        let route = |method: &str, path: &str, perm: &str, desc: &str| PluginRouteSpec {
            response_mode: Default::default(),
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(format!("{PLUGIN_ID}:{perm}")),
            description: desc.into(),
            request_schema: None,
            response_schema: None,
        };
        m.routes = vec![
            route("GET", "/schedules", "read", "List scheduled triggers"),
            route(
                "POST",
                "/schedules",
                "write",
                "Create a civil-time schedule",
            ),
            route("DELETE", "/schedules/{id}", "write", "Cancel a schedule"),
            route("GET", "/jobs", "read", "List background jobs"),
            route(
                "GET",
                "/goals/{session_id}",
                "read",
                "Read active goal for session",
            ),
        ];
        m.settings.category = Some("extensions".into());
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
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-schedules".into(),
            title: "Open Schedules & Jobs".into(),
            keywords: ["cron", "schedule", "timer", "jobs"]
                .map(str::to_string)
                .to_vec(),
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
        hydrate_schedule_owners(&self.schedules, &self.schedule_owners, host).await;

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
                let risk = sample.tool_risk(&d.name);
                json!({
                    "plugin_id": PLUGIN_ID,
                    "name": d.name,
                    "description": d.description,
                    "input_schema": d.input_schema,
                    "read_only": risk.read_only,
                    "mutating": risk.mutating,
                    "elevated": risk.elevated,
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
            let (plugin, host_c, tname) = (self.clone(), host.clone(), tool_name.to_string());
            host.events_handle(
                tool_invoke_topic(tool_name),
                Arc::new(move |env| {
                    let (p, h, name) = (plugin.clone(), host_c.clone(), tname.clone());
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("default");
                        // Session IDs are ordinary data. Verify current visibility even
                        // for superadmins before serving cached tool results.
                        if name != "schedule_create"
                            && authorize_session_via_bus(&h, &env.to_principal(), sid)
                                .await
                                .is_err()
                        {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: PLUGIN_ID.into(),
                                capability: format!("{PLUGIN_ID}:read"),
                                reason: "session access denied".into(),
                            });
                        }
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let out = if matches!(
                            name.as_str(),
                            "schedule_create" | "schedule_list" | "schedule_cancel"
                        ) {
                            handle_schedule_tool(
                                &p.schedules,
                                &p.schedule_owners,
                                &h,
                                &env,
                                &name,
                                sid,
                                args,
                            )
                            .await?
                        } else if !env.caller_superadmin && name == "goal_set" {
                            let title = args
                                .get("title")
                                .and_then(Value::as_str)
                                .ok_or_else(|| RuntimeError::Other("missing title".into()))?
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
                            let goal = SessionGoal {
                                title,
                                acceptance_criteria,
                                updated_at_ms: chrono::Utc::now().timestamp_millis(),
                            };
                            let caller_tenant = normalize_tenant_id(&env.tenant_id);
                            let written = p
                                .goals
                                .set_goal_for_tenant(sid, &caller_tenant, goal.clone())
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            if !written {
                                return Err(RuntimeError::PermissionDenied {
                                    plugin: PLUGIN_ID.to_string(),
                                    capability: format!("{PLUGIN_ID}:write"),
                                    reason: format!(
                                        "session '{sid}' deleted or not owned by caller tenant"
                                    ),
                                });
                            }
                            serde_json::to_string(&goal).unwrap_or_default()
                        } else {
                            let raw = serde_json::to_string(&args)
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            OrchestrationTools::new(sid, p.goals, p.jobs, p.schedules)
                                .call(&name, &raw)
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))?
                        };
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        // 3. Intercept `prompt.assemble` to inject active session Goal.
        let goals_prompt = self.goals.clone();
        host.events_intercept(
            TOPIC_PROMPT_ASSEMBLE,
            30,
            Arc::new(move |mut env, next| {
                let g = goals_prompt.clone();
                Box::pin(async move {
                    if env.payload.get("phase").and_then(Value::as_str) == Some("runtime_reminder")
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

        // 3b. Evict per-session goals, jobs, and session-scoped schedules on session delete.
        let (plugin_del, host_del) = (self.clone(), host.clone());
        host.events_subscribe(
            TOPIC_AGENT_SESSION_DELETED,
            "*",
            Arc::new(move |env| {
                let (p, h) = (plugin_del.clone(), host_del.clone());
                Box::pin(async move {
                    if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID {
                        return;
                    }
                    let Some(sid) = env
                        .payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                    else {
                        return;
                    };
                    let deleted_tenant = normalize_tenant_id(
                        env.payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.tenant_id),
                    );
                    p.goals.clear_goal(sid);
                    p.jobs.clear_session(sid);
                    purge_session_schedules(
                        &p.schedules,
                        &p.schedule_owners,
                        &h,
                        sid,
                        &deleted_tenant,
                    )
                    .await;
                })
            }),
        )?;

        // 4. Spawn background scheduler loop owned strictly by this plugin's EffectStack!
        spawn_scheduler_loop(
            self.schedules.clone(),
            Arc::clone(&self.schedule_owners),
            host,
        );

        // 5. Register isolated HTTP routes `/api/v1/p/agistack.orchestration/*`.
        self.register_routes(host)?;
        Ok(())
    }
}

impl OrchestrationPlugin {
    async fn handle_list_jobs(
        self,
        host: ScopedHostApi,
        req: PluginHttpRequest,
    ) -> PluginHttpResponse {
        let sid = match req.query_param("session_id") {
            Some(raw) => raw,
            None if req.principal.is_platform_superadmin() => "default",
            None => {
                return PluginHttpResponse::error(400, "session_id query parameter is required")
            }
        };
        if let Err(resp) = authorize_session_via_bus(&host, &req.principal, sid).await {
            if resp.status == 404 && req.principal.is_platform_superadmin() {
                return PluginHttpResponse::ok_json(&json!([]));
            }
            return resp;
        }
        PluginHttpResponse::ok_json(&self.jobs.list_for_session(sid))
    }

    async fn handle_get_goal(
        self,
        host: ScopedHostApi,
        req: PluginHttpRequest,
    ) -> PluginHttpResponse {
        let sid = req.param("session_id").unwrap_or("");
        if let Err(resp) = authorize_session_via_bus(&host, &req.principal, sid).await {
            return resp;
        }
        PluginHttpResponse::ok_json(&self.goals.get_goal(sid))
    }

    fn register_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            host.routes_register(
                "GET",
                "/schedules",
                route_handler(move |r| {
                    handle_list_schedules(sc.clone(), Arc::clone(&ow), h.clone(), r)
                }),
            )?;
        }
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            host.routes_register(
                "POST",
                "/schedules",
                route_handler(move |r| {
                    handle_create_schedule(sc.clone(), Arc::clone(&ow), h.clone(), r)
                }),
            )?;
        }
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            host.routes_register(
                "DELETE",
                "/schedules/{id}",
                route_handler(move |r| {
                    handle_delete_schedule(sc.clone(), Arc::clone(&ow), h.clone(), r)
                }),
            )?;
        }
        {
            let (pl, h) = (self.clone(), host.clone());
            host.routes_register(
                "GET",
                "/jobs",
                route_handler(move |r| pl.clone().handle_list_jobs(h.clone(), r)),
            )?;
        }
        {
            let (pl, h) = (self.clone(), host.clone());
            host.routes_register(
                "GET",
                "/goals/{session_id}",
                route_handler(move |r| pl.clone().handle_get_goal(h.clone(), r)),
            )?;
        }
        Ok(())
    }
}

pub struct OrchestrationFactory {
    state_store: Option<Arc<dyn StatePersistencePort>>,
    schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    jobs: JobsService,
}

impl OrchestrationFactory {
    pub fn new(
        state_store: Option<Arc<dyn StatePersistencePort>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        Self {
            state_store,
            schedule_store,
            jobs: JobsService::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn jobs(&self) -> JobsService {
        self.jobs.clone()
    }
}

impl PluginFactory for OrchestrationFactory {
    fn manifest(&self) -> PluginManifestV2 {
        OrchestrationPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin =
            OrchestrationPlugin::new(self.state_store.clone(), self.schedule_store.clone());
        plugin.jobs = self.jobs.clone();
        Arc::new(plugin)
    }
}
