//! Zero-privilege `agistack.skills-rules` and `agistack.workflows` plugins:
//! - `agistack.skills-rules`: discovers skills & project rules, injects static
//!   rules and skill index reminders via `prompt.assemble`, handles dynamic
//!   `skills.{mount,unmount}_dir` and `rules.{mount,unmount}_dir` events from
//!   external declarative plugins, subscribes to `workspace.switched`.
//! - `agistack.workflows`: manages declarative multi-step workflows, handles
//!   `workflows.{mount,unmount}_dir`, executes workflow steps via `agent.command.send_message`.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_contracts::ToggleSkillRequest;
use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR,
    TOPIC_SKILLS_MOUNT_DIR, TOPIC_SKILLS_UNMOUNT_DIR, TOPIC_TOOLS_CATALOG, TOPIC_WORKSPACE_RELOAD,
    TOPIC_WORKSPACE_SWITCHED,
};
use agistack_harness::{
    ProjectRulesCatalog, SkillCatalog, SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventSubscribeSpec,
    PluginDependencySpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

pub const SKILLS_PLUGIN_ID: &str = "agistack.skills-rules";

#[derive(Debug, Default, Deserialize)]
struct ReloadWorkspaceRequest {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    roots: Vec<String>,
}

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
        m.dependencies = vec![PluginDependencySpec {
            target: "capability:dev-workspace".into(),
            version_range: None,
            optional: true,
        }];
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
            "event:request:agent.command.authorize".into(),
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
                short_circuit: false,
                topic: TOPIC_PROMPT_ASSEMBLE.into(),
                priority: 15,
                description: "Provide turn-scoped project rules and skills".into(),
            },
            EventInterceptSpec {
                short_circuit: false,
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
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/skills".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "List discovered skills".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "PUT".into(),
                path: "/skills/{name}".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{SKILLS_PLUGIN_ID}:manage")),
                description: "Enable or disable a skill".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/rules".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "List discovered project rules".into(),
                request_schema: None,
                response_schema: None,
            },
            PluginRouteSpec {
                response_mode: Default::default(),
                method: "POST".into(),
                path: "/reload".into(),
                auth: RouteAuthMode::Required,
                permission: Some(format!("{SKILLS_PLUGIN_ID}:manage")),
                description: "Reload skills and rules from current root".into(),
                request_schema: None,
                response_schema: None,
            },
        ];
        super::workspace_sync::declare(&mut m);
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SkillsRulesPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // Shared catalogs are for management. Model and tool calls derive isolated views.
        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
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
                        if phase == "workspace" {
                            let roots = super::tools_workspace::resolve_call_roots(
                                &env,
                                r.workspace_roots(),
                                is_cloud,
                            )?;
                            if let Some(block) = r.scoped_to(&roots).render_static_section() {
                                sections.push(Value::String(block));
                            }
                            if let Some(index) = s.scoped_to(&roots).render_index_reminder() {
                                sections.push(Value::String(index));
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
        let rules = self.rules.clone();
        let skills = self.skills.clone();
        agistack_harness::event_bridge::register_scoped_tool_host(
            host,
            th,
            &[LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL],
            &[],
            &[],
            move |env| {
                let roots = super::tools_workspace::resolve_call_roots(
                    env,
                    rules.workspace_roots(),
                    is_cloud,
                )?;
                Ok(Arc::new(SkillTools::new(skills.scoped_to(&roots))))
            },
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
        let skills = self.skills.clone();
        let rules = self.rules.clone();
        super::workspace_sync::bind(host, move |roots, _| {
            skills.set_workspace_roots(&roots);
            rules.set_workspace_roots(&roots);
        })
        .await?;

        // 5. Register isolated routes `/api/v1/p/agistack.skills-rules/*`.
        {
            let skills = self.skills.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            host.routes_register(
                "GET",
                "/skills",
                route_handler(move |req| {
                    let s = skills.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    async move {
                        if let Some(sid) = req.query_param("session_id") {
                            match super::workspace_sync::session_roots(
                                &api,
                                catalog.workspace_roots(),
                                &req.principal,
                                sid,
                                false,
                            )
                            .await
                            {
                                Ok(roots) => {
                                    PluginHttpResponse::ok_json(&s.scoped_to(&roots).list())
                                }
                                Err(resp) => resp,
                            }
                        } else {
                            PluginHttpResponse::ok_json(&s.list())
                        }
                    }
                }),
            )?;
        }
        {
            let skills = self.skills.clone();
            let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
            host.routes_register(
                "PUT",
                "/skills/{name}",
                route_handler(move |req| {
                    let s = skills.clone();
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: toggling host workspace skills requires platform superadmin in cloud profile",
                            );
                        }
                        let name = req.param("name").unwrap_or("");
                        let body: ToggleSkillRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let enabled = body.enabled;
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
            let catalog = self.rules.clone();
            let api = host.clone();
            host.routes_register(
                "GET",
                "/rules",
                route_handler(move |req| {
                    let r = rules.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    async move {
                        if let Some(sid) = req.query_param("session_id") {
                            match super::workspace_sync::session_roots(
                                &api,
                                catalog.workspace_roots(),
                                &req.principal,
                                sid,
                                false,
                            )
                            .await
                            {
                                Ok(roots) => {
                                    PluginHttpResponse::ok_json(&r.scoped_to(&roots).list())
                                }
                                Err(resp) => resp,
                            }
                        } else {
                            PluginHttpResponse::ok_json(&r.list())
                        }
                    }
                }),
            )?;
        }
        {
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
            host.routes_register(
                "POST",
                "/reload",
                route_handler(move |req| {
                    let s = skills.clone();
                    let r = rules.clone();
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: host workspace skills/rules reload requires platform superadmin in cloud profile",
                            );
                        }
                        let body: ReloadWorkspaceRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let raw_roots = if body.roots.is_empty() {
                            body.root.into_iter().filter(|root| !root.trim().is_empty()).collect()
                        } else {
                            body.roots
                        };
                        if !raw_roots.is_empty() {
                            let roots = match super::dev_workspace_registry::validated_folders(&raw_roots) {
                                Ok(roots) => roots,
                                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                            };
                            if r.workspace_roots()!=roots{return PluginHttpResponse::error(409,"workspace must be switched through dev-workspace");}
                        }
                        s.reload();
                        r.reload();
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
    workspace_root: PathBuf,
}

impl SkillsRulesFactory {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root: super::dev_workspace_registry::canonicalize_or_keep(&workspace_root),
        }
    }
}

impl PluginFactory for SkillsRulesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SkillsRulesPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SkillsRulesPlugin::new(self.workspace_root.clone()))
    }
}
