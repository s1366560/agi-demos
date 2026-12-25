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
use agistack_core::ports::session_document::{SessionDocumentError, SessionDocumentPort};
use agistack_core::ports::ToolHost;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::schedules::{
    handle_create_schedule, handle_delete_schedule, handle_list_schedules, handle_schedule_tool,
    hydrate_schedule_owners, purge_session_schedules, spawn_scheduler_loop, ScheduleOwnersMap,
};
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_agent_runtime_contracts::{
    authorize_session_via_bus, normalize_tenant_id, request_session_owner,
};

pub const PLUGIN_ID: &str = "agistack.orchestration";

fn goal_error(error: SessionDocumentError) -> RuntimeError {
    if error == SessionDocumentError::Forbidden {
        RuntimeError::PermissionDenied {
            plugin: PLUGIN_ID.to_string(),
            capability: "session:tenant_isolation".into(),
            reason: error.to_string(),
        }
    } else {
        RuntimeError::Other(error.to_string())
    }
}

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
        let mut m = crate::manifest();
        m.runtime.parallel = false;
        m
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
        let shared = self.schedules.ledger.is_none()
            && host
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
            if *tool_name == "schedule_create" {
                host.events_handle_with_journal(
                    &tool_invoke_topic(tool_name),
                    "agistack.orchestration:write",
                    move |env, j| {
                        let (p, h) = (plugin.clone(), host_c.clone());
                        async move {
                            let user = j
                                .and_then(|j| j.bound_principal())
                                .ok()
                                .filter(|a| a.tenant_id == env.tenant_id)
                                .map(|a| a.user_id);
                            let sid = env.payload["session_id"].as_str().unwrap_or("default");
                            let output = handle_schedule_tool(
                                &p.schedules,
                                &p.schedule_owners,
                                &h,
                                &env,
                                ("schedule_create", user),
                                sid,
                                env.payload["arguments"].clone(),
                            )
                            .await?;
                            Ok(json!({"output":output}))
                        }
                    },
                )?;
                continue;
            }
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
                        let owner = request_session_owner(&h, &env.to_principal(), sid).await?;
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
                                (&name, None),
                                sid,
                                args,
                            )
                            .await?
                        } else if name == "goal_get" && p.goals.documents.is_some() {
                            let goal = p.goals.read_goal(sid, &owner).await.map_err(goal_error)?;
                            json!(goal).to_string()
                        } else if name == "goal_set" {
                            let actor = env.to_principal();
                            let proposed = crate::policy::evaluate(
                                &h,
                                &actor,
                                "goal.set",
                                json!({"args":args,"now_ms":chrono::Utc::now().timestamp_millis()}),
                            )
                            .await?;
                            let goal: SessionGoal = serde_json::from_value(proposed)
                                .map_err(|_| RuntimeError::Other("invalid goal".into()))?;
                            if env.caller_superadmin && p.goals.documents.is_none() {
                                p.goals.set_goal(sid, goal.clone());
                                return Ok(json!({"output":json!(goal).to_string()}));
                            }
                            let written = p
                                .goals
                                .write_goal(sid, &owner, &goal)
                                .await
                                .map_err(goal_error)?;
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
                                .map_err(|e| match e {
                                    agistack_core::ports::CoreError::ToolRejected(msg) => {
                                        env.reject_tool(msg)
                                    }
                                    other => RuntimeError::Other(other.to_string()),
                                })?
                        };
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        // 3. Intercept `prompt.assemble` to inject active session Goal.
        let goals_prompt = self.goals.clone();
        let goal_host = host.clone();
        host.events_intercept(
            TOPIC_PROMPT_ASSEMBLE,
            30,
            Arc::new(move |mut env, next| {
                let g = goals_prompt.clone();
                let h = goal_host.clone();
                Box::pin(async move {
                    if env.payload.get("phase").and_then(Value::as_str) == Some("runtime_reminder")
                    {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if let Some(goal) = g
                            .read_goal(sid, &normalize_tenant_id(&env.tenant_id))
                            .await
                            .map_err(goal_error)?
                        {
                            let mut sections = env
                                .payload
                                .get("sections")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let reminder = crate::policy::evaluate(
                                &h,
                                &env.to_principal(),
                                "goal.reminder",
                                json!(goal),
                            )
                            .await?;
                            if !reminder.is_string() {
                                return Err(RuntimeError::Other("invalid goal reminder".into()));
                            }
                            sections.push(reminder);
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
        )?;

        // 5. Register isolated HTTP routes `/api/v1/p/agistack.orchestration/*`.
        self.register_routes(host, shared)?;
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
            if resp.status == 404
                && req.principal.is_platform_superadmin()
                && req.query_param("view") != Some("attention")
            {
                return PluginHttpResponse::ok_json(&json!([]));
            }
            return resp;
        }
        if req.query_param("view") == Some("attention") {
            return match self.jobs.issues_for_session(sid) {
                Ok(rows) => {
                    PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store")
                }
                Err(_) => PluginHttpResponse::error(503, "job state unavailable"),
            };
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
        match self.goals.read_goal(sid, &owner).await {
            Ok(goal) => PluginHttpResponse::ok_json(&goal),
            Err(error) => {
                let status = match error {
                    SessionDocumentError::Forbidden => 403,
                    SessionDocumentError::NotFound => 404,
                    SessionDocumentError::Conflict => 409,
                    SessionDocumentError::Unavailable => 503,
                };
                PluginHttpResponse::error(status, error.to_string())
            }
        }
    }

    fn schedule_route<F, Fut>(
        &self,
        host: &ScopedHostApi,
        shared: bool,
        method: &str,
        path: &str,
        handler: F,
    ) -> RuntimeResult<()>
    where
        F: Fn(
                ScheduleService,
                ScheduleOwnersMap,
                ScopedHostApi,
                PluginHttpRequest,
                Option<agistack_plugin_sdk::native::journal::ScopedJournal>,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: std::future::Future<Output = PluginHttpResponse> + Send + 'static,
    {
        let schedules = self.schedules.clone();
        let owners = self.schedule_owners.clone();
        let h = host.clone();
        let call = move |request, journal| {
            handler(
                schedules.clone(),
                owners.clone(),
                h.clone(),
                request,
                journal,
            )
        };
        // Project ledgers have their own permission and publication checks.
        // Only legacy standalone hosts need the caller-bound journal.
        if !shared {
            host.routes_register(method, path, route_handler(move |r| call(r, None)))?;
            return Ok(());
        }
        host.routes_register_with_journal(method, path, move |r, j| {
            let task = j
                .ok()
                .filter(|j| j.shared_scheduling())
                .map(|j| call(r, Some(j)));
            async move {
                match task {
                    Some(task) => task.await,
                    None => PluginHttpResponse::error(403, "schedule journal denied"),
                }
            }
        })
    }

    fn register_routes(&self, host: &ScopedHostApi, shared: bool) -> RuntimeResult<()> {
        for method in ["GET", "POST"] {
            self.schedule_route(
                host,
                shared,
                method,
                "/legacy",
                crate::schedules::legacy::handle,
            )?;
        }
        self.schedule_route(host, shared, "GET", "/schedules", handle_list_schedules)?;
        self.schedule_route(host, shared, "POST", "/schedules", handle_create_schedule)?;
        self.schedule_route(
            host,
            shared,
            "DELETE",
            "/schedules/{id}",
            handle_delete_schedule,
        )?;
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
    documents: Option<Arc<dyn SessionDocumentPort>>,
    ledger: Option<Arc<dyn crate::ScheduleLedger>>,
    history: crate::schedules::authority::History,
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
            documents: None,
            ledger: None,
            history: Default::default(),
            state_store,
            schedule_store,
            jobs: JobsService::new(),
        }
    }

    pub fn with_documents(
        goals: Arc<dyn SessionDocumentPort>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        Self {
            documents: Some(goals),
            ..Self::new(None, schedule_store)
        }
    }

    pub fn with_ledger(mut self, ledger: Arc<dyn crate::ScheduleLedger>) -> Self {
        self.ledger = Some(ledger);
        self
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
        if !matches!(base_version, "0.2.1" | "0.2.2" | "0.3.0" | "0.3.1") {
            return None;
        }
        let mut old = self.guest_contract();
        old.version = base_version.into();
        old.runtime.parallel = matches!(base_version, "0.3.0" | "0.3.1");
        old.permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(old)
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let shared = self.ledger.as_ref().is_some_and(|l| l.shared());
        let mut plugin = OrchestrationPlugin::new(
            self.state_store.clone(),
            if shared {
                None
            } else {
                self.schedule_store.clone()
            },
        );
        if shared {
            plugin.schedules.store = self.schedule_store.clone();
        }
        plugin.goals.documents = self.documents.clone();
        plugin.schedules.ledger = self.ledger.clone();
        plugin.schedules.authority =
            crate::schedules::authority::Authority::new(self.history.clone());
        plugin.jobs = self.jobs.clone();
        Arc::new(plugin)
    }
}

#[cfg(test)]
mod tool_rejection_tests {
    use super::*;
    use agistack_core::ports::{CoreError, ToolHost};

    #[tokio::test]
    async fn orchestration_tools_invalid_inputs_return_tool_rejected() {
        let tools = OrchestrationTools::new(
            "sess-1",
            GoalService::new(),
            JobsService::new(),
            ScheduleService::new(),
        );
        assert!(matches!(
            tools.call("goal_get", "{bad").await.unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tools.call("goal_set", "{}").await.unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tools.call("schedule_cancel", "{}").await.unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tools.call("unknown_tool", "{}").await.unwrap_err(),
            CoreError::ToolRejected(_)
        ));
    }
}
