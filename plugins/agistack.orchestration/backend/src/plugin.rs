//! Zero-privilege `agistack.orchestration` plugin:
//! Self-contained Goals, Jobs, Civil-Time Schedules, background scheduler loop
//! bound strictly to `EffectStack` (aborted cleanly on unload!), prompt Goal
//! reminder, tools, isolated routes `/api/v1/p/agistack.orchestration/*`, and
//! self-contained `schedules` UI view declaration.

use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{
    GoalService, GoalStore, JobsService, OrchestrationTools, SchedulePersistencePort,
    ScheduleService, SessionGoal,
};
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_AGENT_SESSION_DELETED, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG,
};
use agistack_core::ports::ToolHost;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::schedules::{
    handle_create_schedule, handle_delete_schedule, handle_list_schedules, handle_schedule_tool,
    hydrate_schedule_owners, purge_session_schedules, spawn_scheduler_loop, ScheduleOwnersMap,
};
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_agent_runtime_contracts::{authorize_session_via_bus, normalize_tenant_id};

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
    restore_failed: bool,
}

impl OrchestrationPlugin {
    pub fn new(
        state_store: Option<Arc<dyn GoalStore>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        let goals = GoalService::new();
        let goals_failed = state_store.is_some_and(|st| goals.attach_persistence(st).is_err());
        let schedules = schedule_store
            .map(ScheduleService::with_persistence)
            .transpose();
        let restore_failed = goals_failed || schedules.is_err();
        let schedules = schedules.ok().flatten().unwrap_or_default();
        Self {
            restore_failed,
            goals,
            jobs: JobsService::new(),
            schedules,
            schedule_owners: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for OrchestrationPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if self.restore_failed {
            return Err(RuntimeError::Other(
                "goal or schedule restore failed".into(),
            ));
        }
        hydrate_schedule_owners(&self.schedules, &self.schedule_owners, host).await?;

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
        let shared = host
            .journal("agistack.orchestration:write")
            .is_ok_and(|j| j.shared_scheduling());
        for tool_name in ORCHESTRATION_TOOLS {
            if shared
                && matches!(
                    *tool_name,
                    "schedule_create" | "schedule_list" | "schedule_cancel"
                )
            {
                crate::schedules::shared::register_tool(host, tool_name)?;
                continue;
            }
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
        let owner = match authorize_session_via_bus(&host, &req.principal, sid).await {
            Ok(owner) => owner,
            Err(resp) => return resp,
        };
        if req.query_param("legacy") == Some("1") {
            if !req.principal.is_platform_superadmin() || owner != req.principal.tenant_id {
                return PluginHttpResponse::error(
                    403,
                    "legacy export requires administrator in current tenant",
                );
            }
            return match host.storage_get(&owner, &format!("goal:{sid}")).await {
                Ok(Some(raw)) => match serde_json::from_value::<SessionGoal>(raw) {
                    Ok(goal) => {
                        PluginHttpResponse::ok_json(&goal).with_header("Cache-Control", "no-store")
                    }
                    Err(_) => PluginHttpResponse::error(503, "invalid legacy goal"),
                },
                Ok(None) => PluginHttpResponse::error(404, "legacy goal not found"),
                Err(_) => PluginHttpResponse::error(503, "legacy storage unavailable"),
            };
        }
        PluginHttpResponse::ok_json(&self.goals.get_goal(sid))
    }

    fn register_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        for method in ["GET", "POST"] {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            let shared = host
                .journal("agistack.orchestration:write")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal(method, "/legacy", move |req, journal| {
                let (sc, ow, h) = (sc.clone(), ow.clone(), h.clone());
                async move {
                    let journal = match journal {
                        Ok(j) if j.shared_scheduling() => Some(j),
                        Err(_) if shared => {
                            return PluginHttpResponse::error(403, "schedule journal denied")
                        }
                        _ => None,
                    };
                    crate::schedules::legacy::handle(sc, ow, h, req, journal).await
                }
            })?;
        }
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            let shared = host
                .journal("agistack.orchestration:write")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal("GET", "/schedules", move |r, j| {
                let (sc, ow, h) = (sc.clone(), ow.clone(), h.clone());
                async move {
                    let journal = match j {
                        Ok(j) if j.shared_scheduling() => Some(j),
                        Err(_) if shared => {
                            return PluginHttpResponse::error(403, "schedule journal denied")
                        }
                        _ => None,
                    };
                    handle_list_schedules(sc, ow, h, r, journal).await
                }
            })?;
        }
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            let shared = host
                .journal("agistack.orchestration:write")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal("POST", "/schedules", move |r, j| {
                let (sc, ow, h) = (sc.clone(), ow.clone(), h.clone());
                async move {
                    let journal = match j {
                        Ok(j) if j.shared_scheduling() => Some(j),
                        Err(_) if shared => {
                            return PluginHttpResponse::error(403, "schedule journal denied")
                        }
                        _ => None,
                    };
                    handle_create_schedule(sc, ow, h, r, journal).await
                }
            })?;
        }
        {
            let (sc, ow, h) = (
                self.schedules.clone(),
                Arc::clone(&self.schedule_owners),
                host.clone(),
            );
            let shared = host
                .journal("agistack.orchestration:write")
                .is_ok_and(|j| j.shared_scheduling());
            host.routes_register_with_journal("DELETE", "/schedules/{id}", move |r, j| {
                let (sc, ow, h) = (sc.clone(), ow.clone(), h.clone());
                async move {
                    let journal = match j {
                        Ok(j) if j.shared_scheduling() => Some(j),
                        Err(_) if shared => {
                            return PluginHttpResponse::error(403, "schedule journal denied")
                        }
                        _ => None,
                    };
                    handle_delete_schedule(sc, ow, h, r, journal).await
                }
            })?;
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
    state_store: Option<Arc<dyn GoalStore>>,
    schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    jobs: JobsService,
}

impl OrchestrationFactory {
    pub fn new(
        state_store: Option<Arc<dyn GoalStore>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        Self {
            state_store,
            schedule_store,
            jobs: JobsService::new(),
        }
    }

    pub fn jobs(&self) -> JobsService {
        self.jobs.clone()
    }
}

impl PluginFactory for OrchestrationFactory {
    fn manifest(&self) -> PluginManifestV2 {
        OrchestrationPlugin::build_manifest()
    }
    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.1" | "0.2.2") {
            return None;
        }
        let mut old = self.guest_contract();
        old.permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(old)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin =
            OrchestrationPlugin::new(self.state_store.clone(), self.schedule_store.clone());
        plugin.jobs = self.jobs.clone();
        Arc::new(plugin)
    }
}
