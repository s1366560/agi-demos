//! Zero-privilege `agistack.skills-rules` and `agistack.workflows` plugins:
//! - `agistack.skills-rules`: discovers skills & project rules, injects static
//!   rules and skill index reminders via `prompt.assemble`, handles dynamic
//!   `skills.{mount,unmount}_dir` and `rules.{mount,unmount}_dir` events from
//!   external declarative plugins, subscribes to `workspace.switched`.
//! - `agistack.workflows`: manages declarative multi-step workflows, handles
//!   `workflows.{mount,unmount}_dir`, executes workflow steps via `agent.command.send_message`.

use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::PathBuf;
use std::sync::Arc;

use crate::{
    ProjectRulesCatalog, SkillCatalog, SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};
use agistack_agent_runtime_contracts::TOPIC_PROMPT_ASSEMBLE;
use agistack_core::ports::ToolHost;
use agistack_skills_rules_contracts::ToggleSkillRequest;
use agistack_skills_rules_contracts::{
    TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_MOUNT_DIR,
    TOPIC_SKILLS_UNMOUNT_DIR,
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
    access: Arc<dyn WorkspaceAccess>,
    skills: SkillCatalog,
    rules: ProjectRulesCatalog,
}

impl SkillsRulesPlugin {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        let user_skills = std::env::var("HOME")
            .ok()
            .map(|h| PathBuf::from(h).join(".agistack").join("skills"));
        let skills = SkillCatalog::discover(&workspace_root, user_skills.as_deref());
        let rules = ProjectRulesCatalog::discover(&workspace_root);
        Self {
            skills,
            rules,
            access,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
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
                            let roots = agistack_workspace_policy::resolve_call_roots(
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
                let roots = agistack_workspace_policy::resolve_call_roots(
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
        self.access
            .subscribe(
                host,
                Arc::new(move |roots, _| {
                    skills.set_workspace_roots(&roots);
                    rules.set_workspace_roots(&roots);
                }),
            )
            .await?;

        // 5. Register isolated routes `/api/v1/p/agistack.skills-rules/*`.
        {
            let skills = self.skills.clone();
            let access = self.access.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            host.routes_register(
                "GET",
                "/skills",
                route_handler(move |req| {
                    let s = skills.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    let access = access.clone();
                    async move {
                        if let Some(sid) = req.query_param("session_id") {
                            match access
                                .session_roots(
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
            let access = self.access.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            host.routes_register(
                "GET",
                "/rules",
                route_handler(move |req| {
                    let r = rules.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    let access = access.clone();
                    async move {
                        if let Some(sid) = req.query_param("session_id") {
                            match access
                                .session_roots(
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
            let access = self.access.clone();
            let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
            host.routes_register(
                "POST",
                "/reload",
                route_handler(move |req| {
                    let s = skills.clone();
                    let r = rules.clone();
                    let access=access.clone();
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
                            let roots = match access.validated_folders(&raw_roots) {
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
    access: Arc<dyn WorkspaceAccess>,
    workspace_root: PathBuf,
}

impl SkillsRulesFactory {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        Self {
            workspace_root,
            access,
        }
    }
}

impl PluginFactory for SkillsRulesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SkillsRulesPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SkillsRulesPlugin::new(
            self.workspace_root.clone(),
            self.access.clone(),
        ))
    }
}
