//! Zero-privilege `agistack.skills-rules` and `agistack.workflows` plugins:
//! - `agistack.skills-rules`: discovers skills & project rules, injects static
//!   rules and skill index reminders via `prompt.assemble`, handles dynamic
//!   `skills.{mount,unmount}_dir` and `rules.{mount,unmount}_dir` events from
//!   external declarative plugins, subscribes to `workspace.switched`.
//! - `agistack.workflows`: manages declarative multi-step workflows, handles
//!   `workflows.{mount,unmount}_dir`, executes workflow steps via `agent.command.send_message`.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_SEND, TOPIC_PROMPT_ASSEMBLE, TOPIC_RULES_MOUNT_DIR,
    TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_MOUNT_DIR, TOPIC_SKILLS_UNMOUNT_DIR, TOPIC_TOOLS_CATALOG,
    TOPIC_WORKFLOWS_MOUNT_DIR, TOPIC_WORKFLOWS_UNMOUNT_DIR, TOPIC_WORKSPACE_RELOAD,
    TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{
    ProjectRulesCatalog, SkillCatalog, SkillTools, StatePersistencePort, WorkflowDefinition,
    WorkflowExecutorPort, WorkflowService, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

pub const SKILLS_PLUGIN_ID: &str = "agistack.skills-rules";
pub const WORKFLOWS_PLUGIN_ID: &str = "agistack.workflows";

// ---------------------------------------------------------------------------
// 1. agistack.skills-rules
// ---------------------------------------------------------------------------

pub struct SkillsRulesPlugin {
    skills: SkillCatalog,
    rules: ProjectRulesCatalog,
}

impl SkillsRulesPlugin {
    pub fn new(workspace_root: PathBuf) -> Self {
        let user_skills = std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(".agistack").join("skills"));
        let skills = SkillCatalog::discover(&workspace_root, user_skills.as_deref());
        let rules = ProjectRulesCatalog::discover(&workspace_root);
        Self { skills, rules }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            SKILLS_PLUGIN_ID,
            "Skills & Project Rules",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Progressive-disclosure SKILL.md catalog and workspace project rules (AGENTS.md / .agistack/rules)."
                .into();
        m.category = "knowledge".into();
        m.provides = vec![
            "capability:skills".into(),
            "capability:project-rules".into(),
            format!("tool:{LOAD_SKILL_TOOL}"),
            format!("tool:{READ_SKILL_RESOURCE_TOOL}"),
        ];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_PROMPT_ASSEMBLE}"),
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic(LOAD_SKILL_TOOL)),
            format!(
                "event:handle:{}",
                tool_invoke_topic(READ_SKILL_RESOURCE_TOOL)
            ),
            format!("event:handle:{TOPIC_SKILLS_MOUNT_DIR}"),
            format!("event:handle:{TOPIC_SKILLS_UNMOUNT_DIR}"),
            format!("event:handle:{TOPIC_RULES_MOUNT_DIR}"),
            format!("event:handle:{TOPIC_RULES_UNMOUNT_DIR}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_RELOAD}"),
            "route:register:/skills*".into(),
            "route:register:/rules*".into(),
            "route:register:/reload".into(),
        ];
        m.permissions.declares = vec![DeclaredPermission {
            id: format!("{SKILLS_PLUGIN_ID}:manage"),
            description: "Enable or disable workspace skills".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        }];
        m.events.subscribes = vec![
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Re-discover skills and rules on workspace switch".into(),
            },
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_RELOAD.into(),
                description: "Reload skills and rules from disk".into(),
            },
        ];
        m.events.intercepts = vec![
            EventInterceptSpec {
                topic: TOPIC_PROMPT_ASSEMBLE.into(),
                priority: 15,
                description: "Inject static rules prefix and dynamic skill index reminder".into(),
            },
            EventInterceptSpec {
                topic: TOPIC_TOOLS_CATALOG.into(),
                priority: 25,
                description: "Advertise load_skill and read_skill_resource tools".into(),
            },
        ];
        for topic in [
            tool_invoke_topic(LOAD_SKILL_TOOL),
            tool_invoke_topic(READ_SKILL_RESOURCE_TOOL),
            TOPIC_SKILLS_MOUNT_DIR.to_string(),
            TOPIC_SKILLS_UNMOUNT_DIR.to_string(),
            TOPIC_RULES_MOUNT_DIR.to_string(),
            TOPIC_RULES_UNMOUNT_DIR.to_string(),
        ] {
            m.events.handles.push(EventHandleSpec {
                topic,
                description: "Skills & Rules bus handler".into(),
                input_schema: None,
                output_schema: None,
            });
        }
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/skills".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "List discovered skills".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "PUT".into(),
                path: "/skills/{name}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{SKILLS_PLUGIN_ID}:manage")),
                description: "Enable or disable a skill".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "GET".into(),
                path: "/rules".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "List discovered project rules".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/reload".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{SKILLS_PLUGIN_ID}:manage")),
                description: "Reload skills and rules from current root".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SkillsRulesPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // 1. Prompt assembly: static project rules + runtime skills index reminder.
        {
            let rules = self.rules.clone();
            let skills = self.skills.clone();
            host.events_intercept(
                TOPIC_PROMPT_ASSEMBLE,
                15,
                Arc::new(move |mut env, next| {
                    let r = rules.clone();
                    let s = skills.clone();
                    Box::pin(async move {
                        let phase = env
                            .payload
                            .get("phase")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let mut sections = env
                            .payload
                            .get("sections")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        if phase == "static" {
                            if let Some(block) = r.render_static_section() {
                                sections.push(Value::String(block));
                            }
                        } else if phase == "runtime_reminder" {
                            if let Some(idx) = s.render_index_reminder() {
                                let trimmed = idx
                                    .trim()
                                    .trim_start_matches("<system-reminder>")
                                    .trim_end_matches("</system-reminder>")
                                    .trim()
                                    .to_string();
                                if !trimmed.is_empty() {
                                    sections.push(Value::String(trimmed));
                                }
                            }
                        }
                        env.payload["sections"] = Value::Array(sections);
                        next(env).await
                    })
                }),
            )?;
        }

        // 2. Tools catalog & handlers (`load_skill`, `read_skill_resource`).
        let th: Arc<dyn ToolHost> = Arc::new(SkillTools::new(self.skills.clone()));
        agistack_harness::event_bridge::register_tool_host_on_event_bus(
            host,
            th,
            &[LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL],
            &[],
            &[],
        )?;

        // 3. External declarative plugin mount/unmount handlers via Host Event Bus!
        {
            let skills = self.skills.clone();
            host.events_handle(
                TOPIC_SKILLS_MOUNT_DIR,
                Arc::new(move |env| {
                    let s = skills.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env
                            .payload
                            .get("dir")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing dir".into()))?;
                        s.register_plugin_root(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true, "skills_count": s.list().len() }))
                    })
                }),
            )?;
        }
        {
            let skills = self.skills.clone();
            host.events_handle(
                TOPIC_SKILLS_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let s = skills.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        s.unregister_plugin_root(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
            )?;
        }
        {
            let rules = self.rules.clone();
            host.events_handle(
                TOPIC_RULES_MOUNT_DIR,
                Arc::new(move |env| {
                    let r = rules.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env
                            .payload
                            .get("dir")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing dir".into()))?;
                        r.register_plugin_dir(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true, "rules_count": r.list().len() }))
                    })
                }),
            )?;
        }
        {
            let rules = self.rules.clone();
            host.events_handle(
                TOPIC_RULES_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let r = rules.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        r.unregister_plugin_dir(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
            )?;
        }

        // 4. Subscribe to `workspace.switched` and `workspace.reload`.
        for topic in [TOPIC_WORKSPACE_SWITCHED, TOPIC_WORKSPACE_RELOAD] {
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            host.events_subscribe(
                topic,
                "*",
                Arc::new(move |env| {
                    let s = skills.clone();
                    let r = rules.clone();
                    Box::pin(async move {
                        let roots = super::extract_workspace_roots(&env.payload);
                        if !roots.is_empty() {
                            s.set_workspace_roots(&roots);
                            r.set_workspace_roots(&roots);
                        }
                    })
                }),
            )?;
        }

        // 5. Register isolated routes `/api/v1/p/agistack.skills-rules/*`.
        {
            let skills = self.skills.clone();
            host.routes_register(
                "GET",
                "/skills",
                route_handler(move |_req| {
                    let s = skills.clone();
                    async move { PluginHttpResponse::ok_json(&s.list()) }
                }),
            )?;
        }
        {
            let skills = self.skills.clone();
            host.routes_register(
                "PUT",
                "/skills/{name}",
                route_handler(move |req| {
                    let s = skills.clone();
                    async move {
                        let name = req.param("name").unwrap_or("");
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                        if s.set_enabled(name, enabled).is_none() {
                            return PluginHttpResponse::error(
                                404,
                                format!("unknown skill '{name}'"),
                            );
                        }
                        PluginHttpResponse::ok_json(&json!({ "name": name, "enabled": enabled }))
                    }
                }),
            )?;
        }
        {
            let rules = self.rules.clone();
            host.routes_register(
                "GET",
                "/rules",
                route_handler(move |_req| {
                    let r = rules.clone();
                    async move { PluginHttpResponse::ok_json(&r.list()) }
                }),
            )?;
        }
        {
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            host.routes_register(
                "POST",
                "/reload",
                route_handler(move |req| {
                    let s = skills.clone();
                    let r = rules.clone();
                    async move {
                        if let Ok(body) = req.json_value() {
                            let roots = super::extract_workspace_roots(&body);
                            if !roots.is_empty() {
                                s.set_workspace_roots(&roots);
                                r.set_workspace_roots(&roots);
                            } else {
                                s.reload();
                                r.reload();
                            }
                        } else {
                            s.reload();
                            r.reload();
                        }
                        PluginHttpResponse::ok_json(&json!({
                            "skills_count": s.list().len(),
                            "rules_count": r.list().len(),
                        }))
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct SkillsRulesFactory {
    workspace_roots: Vec<PathBuf>,
}

impl SkillsRulesFactory {
    #[allow(dead_code)]
    pub fn new(workspace_root: PathBuf) -> Self {
        Self::new_multi(vec![workspace_root])
    }

    pub fn new_multi(workspace_roots: Vec<PathBuf>) -> Self {
        Self { workspace_roots }
    }
}

impl PluginFactory for SkillsRulesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SkillsRulesPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let primary = self
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let plugin = SkillsRulesPlugin::new(primary);
        if self.workspace_roots.len() > 1 {
            plugin.skills.set_workspace_roots(&self.workspace_roots);
            plugin.rules.set_workspace_roots(&self.workspace_roots);
        }
        Arc::new(plugin)
    }
}

// ---------------------------------------------------------------------------
// 2. agistack.workflows
// ---------------------------------------------------------------------------

struct EventBusWorkflowExecutor {
    host: ScopedHostApi,
    principal: PrincipalContext,
}

#[async_trait]
impl WorkflowExecutorPort for EventBusWorkflowExecutor {
    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> agistack_core::ports::CoreResult<String> {
        let res = self
            .host
            .events_request(
                &self.principal,
                TOPIC_AGENT_CMD_SEND,
                json!({
                    "session_id": session_id,
                    "message": prompt,
                    "preset_id": preset_id,
                }),
            )
            .await
            .map_err(|e| agistack_core::ports::CoreError::Tool(e.to_string()))?;
        Ok(res
            .get("final_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    async fn run_ptc_script(
        &self,
        session_id: &str,
        program_id: &str,
        source: &str,
        allowed_tools: &[String],
    ) -> agistack_core::ports::CoreResult<String> {
        let res = self
            .host
            .events_request(
                &self.principal,
                tool_invoke_topic("run_code"),
                json!({
                    "session_id": session_id,
                    "arguments": {
                        "program_id": program_id,
                        "source": source,
                        "allowed_tools": allowed_tools,
                    }
                }),
            )
            .await
            .map_err(|e| agistack_core::ports::CoreError::Tool(e.to_string()))?;
        Ok(res
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    fn request_gate_approval(&self, _session_id: &str, gate_id: &str, _prompt: &str) -> String {
        format!(
            "wf-gate-{gate_id}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        )
    }
}

pub struct WorkflowsPlugin {
    service: WorkflowService,
}

impl WorkflowsPlugin {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        let service = WorkflowService::discover(&workspace_root);
        if let Some(store) = persistence {
            let _ = service.attach_persistence(store);
        }
        Self { service }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            WORKFLOWS_PLUGIN_ID,
            "Declarative Workflows",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Discover, register, and run multi-step YAML workflows over the Host Event Bus.".into();
        m.category = "automation".into();
        m.provides = vec!["capability:workflows".into()];
        m.permissions.required = vec![
            format!("event:handle:{TOPIC_WORKFLOWS_MOUNT_DIR}"),
            format!("event:handle:{TOPIC_WORKFLOWS_UNMOUNT_DIR}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:subscribe:{TOPIC_WORKSPACE_RELOAD}"),
            format!("event:request:{TOPIC_AGENT_CMD_SEND}"),
            format!("event:request:{}", tool_invoke_topic("run_code")),
            "route:register:/workflows*".into(),
        ];
        m.events.subscribes = vec![
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Re-discover workspace workflows".into(),
            },
            EventSubscribeSpec {
                topic: TOPIC_WORKSPACE_RELOAD.into(),
                description: "Reload workflows".into(),
            },
        ];
        m.events.handles = vec![
            EventHandleSpec {
                topic: TOPIC_WORKFLOWS_MOUNT_DIR.into(),
                description: "Mount plugin workflow directory".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: TOPIC_WORKFLOWS_UNMOUNT_DIR.into(),
                description: "Unmount plugin workflow directory".into(),
                input_schema: None,
                output_schema: None,
            },
        ];
        m.routes = vec![
            PluginRouteSpec {
                method: "GET".into(),
                path: "/workflows".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "List available workflows".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/workflows".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Register a workflow definition".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                method: "POST".into(),
                path: "/workflows/{id}/run".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Execute a workflow via Host Event Bus".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for WorkflowsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let svc = self.service.clone();
            host.events_handle(
                TOPIC_WORKFLOWS_MOUNT_DIR,
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env
                            .payload
                            .get("dir")
                            .and_then(Value::as_str)
                            .ok_or_else(|| RuntimeError::Other("missing dir".into()))?;
                        s.register_plugin_dir(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true, "workflows_count": s.list().len() }))
                    })
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            host.events_handle(
                TOPIC_WORKFLOWS_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        s.unregister_plugin_dir(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
            )?;
        }
        for topic in [TOPIC_WORKSPACE_SWITCHED, TOPIC_WORKSPACE_RELOAD] {
            let svc = self.service.clone();
            host.events_subscribe(
                topic,
                "*",
                Arc::new(move |env| {
                    let s = svc.clone();
                    Box::pin(async move {
                        let roots = super::extract_workspace_roots(&env.payload);
                        if !roots.is_empty() {
                            s.set_workspace_roots(&roots);
                        }
                    })
                }),
            )?;
        }

        {
            let svc = self.service.clone();
            host.routes_register(
                "GET",
                "/workflows",
                route_handler(move |_req| {
                    let s = svc.clone();
                    async move { PluginHttpResponse::ok_json(&s.list()) }
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            host.routes_register(
                "POST",
                "/workflows",
                route_handler(move |req| {
                    let s = svc.clone();
                    async move {
                        let def: WorkflowDefinition = match req.json_body() {
                            Ok(d) => d,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        s.register(def.clone());
                        PluginHttpResponse::ok_json(&def)
                    }
                }),
            )?;
        }
        {
            let svc = self.service.clone();
            let host_c = host.clone();
            host.routes_register(
                "POST",
                "/workflows/{id}/run",
                route_handler(move |req| {
                    let s = svc.clone();
                    let h = host_c.clone();
                    async move {
                        let id = req.param("id").unwrap_or("").to_string();
                        let body = req.json_value().unwrap_or_else(|_| json!({}));
                        let sid = body
                            .get("session_id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                format!("wf-{}-{}", id, uuid::Uuid::new_v4().simple())
                            });
                        let exec = EventBusWorkflowExecutor {
                            host: h,
                            principal: req.principal,
                        };
                        match s.run(&id, &sid, &exec).await {
                            Ok(run) => PluginHttpResponse::ok_json(&run),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct WorkflowsFactory {
    workspace_roots: Vec<PathBuf>,
    persistence: Option<Arc<dyn StatePersistencePort>>,
}

impl WorkflowsFactory {
    #[allow(dead_code)]
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self::new_multi(vec![workspace_root], persistence)
    }

    pub fn new_multi(
        workspace_roots: Vec<PathBuf>,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self {
            workspace_roots,
            persistence,
        }
    }
}

impl PluginFactory for WorkflowsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        WorkflowsPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let primary = self
            .workspace_roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let plugin = WorkflowsPlugin::new(primary, self.persistence.clone());
        if self.workspace_roots.len() > 1 {
            plugin.service.set_workspace_roots(&self.workspace_roots);
        }
        Arc::new(plugin)
    }
}
