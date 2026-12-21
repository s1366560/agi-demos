//! Zero-privilege `agistack.skills-rules` plugin:
//! - Discovers layered workspace/runtime/provider/plugin/user skills & project rules.
//! - Injects workspace project rules via `prompt.assemble` (never mutating `messages[0]` with skills).
//! - Publishes durable KV-cache-safe `skill-catalog` and resolves `/name` via `agent.pre_step`.
//! - Exposes the single `skill` tool, tenant-persisted toggles, and CRUD/detail routes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use agistack_agent_runtime_contracts::TOPIC_PROMPT_ASSEMBLE;
use agistack_dev_workspace_contracts::WorkspaceAccess;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_skills_rules_contracts::{
    SkillDetailDto, ToggleSkillRequest, UpsertSkillRequest, TOPIC_SKILLS_CHANGED,
    TOPIC_WORKSPACE_FILE_MUTATED,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

#[path = "mounts.rs"]
pub(crate) mod mounts;
#[path = "provider.rs"]
pub(crate) mod provider;

use crate::dynamic_providers::DynamicSkillHub;
use crate::overrides::{OverrideError, SkillOverrides};
use crate::skills::SkillOrigin;
use crate::watcher::SkillWatchManager;
use crate::{ProjectRulesCatalog, SkillCatalog};
use mounts::Mounts;

pub const SKILLS_PLUGIN_ID: &str = "agistack.skills-rules";

#[derive(Debug, Default, Deserialize)]
struct ReloadWorkspaceRequest {
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    roots: Vec<String>,
}

pub struct SkillsRulesPlugin {
    pub(crate) mounts: Mounts,
    pub(crate) hub: DynamicSkillHub,
    pub(crate) watcher: SkillWatchManager,
    access: Arc<dyn WorkspaceAccess>,
    pub(crate) skills: SkillCatalog,
    pub(crate) rules: ProjectRulesCatalog,
}

impl SkillsRulesPlugin {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        let skills = SkillCatalog::for_profile(&workspace_root, false);
        let rules = ProjectRulesCatalog::discover(&workspace_root);
        let watcher = SkillWatchManager::default();
        watcher.watch_project(&workspace_root);
        Self {
            mounts: Mounts::default(),
            hub: DynamicSkillHub::default(),
            watcher,
            skills,
            rules,
            access,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }

    #[allow(clippy::too_many_arguments)]
    async fn materialize_for_principal(
        api: &ScopedHostApi,
        skills: &SkillCatalog,
        mounts: &Mounts,
        hub: &DynamicSkillHub,
        principal: &PrincipalContext,
        roots: &[PathBuf],
        is_cloud: bool,
    ) -> (SkillCatalog, u64) {
        let root_strs: Vec<String> = roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let tenant_ov = skills
            .overrides
            .load_for_tenant(api, &principal.tenant_id)
            .await;
        let runtime_skills = hub.active_runtime_skills(api);
        let (provider_candidates, _) = hub
            .collect_provider_candidates(api, principal, &root_strs)
            .await;
        let catalog = skills.materialize_view(
            roots,
            mounts.skill_dirs(api),
            runtime_skills,
            provider_candidates,
            Some(&tenant_ov.toggles),
            Some(is_cloud),
        );
        (catalog, tenant_ov.revision)
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SkillsRulesPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");

        // 1. Project rules ONLY in `prompt.assemble` (skills moved to durable `agent.pre_step`).
        {
            let rules = self.rules.clone();
            let api = host.clone();
            let mounts = self.mounts.clone();
            host.events_intercept(
                TOPIC_PROMPT_ASSEMBLE,
                15,
                Arc::new(move |mut env, next| {
                    let r = rules.clone();
                    let api = api.clone();
                    let mounts = mounts.clone();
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
                            let roots = agistack_harness::event_bridge::resolve_call_roots(
                                &env,
                                r.workspace_roots(),
                                is_cloud,
                            )?;
                            let rule_sections = mounts.rules(&api, &r, &roots).sections();
                            let result = provider::policy(
                                &api,
                                &env.to_principal(),
                                "skills.sections",
                                json!({ "rules": rule_sections, "skills": [] }),
                            )
                            .await?;
                            let values = result
                                .as_array()
                                .filter(|items| {
                                    items.len() <= 2 && items.iter().all(Value::is_string)
                                })
                                .ok_or_else(|| {
                                    RuntimeError::Other("invalid workspace prompt".into())
                                })?;
                            sections.extend_from_slice(values);
                        }
                        env.payload["sections"] = Value::Array(sections);
                        next(env).await
                    })
                }),
            )?;
        }

        // 2. Single `skill` tool, durable `agent.pre_step`, directory mounts, dynamic providers.
        self.register_tools(host, is_cloud)?;
        self.register_pre_step(host, is_cloud)?;
        self.mounts.register(host)?;
        self.hub.register_handlers(host)?;

        // 3. Synchronous invalidation on host write/edit/patch file mutations.
        {
            let watcher = self.watcher.clone();
            let skills = self.skills.clone();
            let api = host.clone();
            host.events_subscribe(
                TOPIC_WORKSPACE_FILE_MUTATED,
                "*",
                Arc::new(move |env| {
                    let watcher = watcher.clone();
                    let skills = skills.clone();
                    let api = api.clone();
                    Box::pin(async move {
                        let path = env
                            .payload
                            .get("path")
                            .or_else(|| env.payload.get("raw_path"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if watcher.observe_host_mutation(path) {
                            skills.reload();
                            let _ = api
                                .events_publish(
                                    &env.to_principal(),
                                    TOPIC_SKILLS_CHANGED,
                                    json!({ "reason": "file_mutated", "path": path }),
                                )
                                .await;
                        }
                    })
                }),
            )?;
        }

        // 4. Subscribe to `workspace.switched` and `workspace.reload` + background watcher.
        let skills = self.skills.clone();
        let rules = self.rules.clone();
        let watcher = self.watcher.clone();
        let revision = Arc::new(AtomicU32::new(0));
        let updated = revision.clone();
        self.access
            .subscribe(
                host,
                Arc::new(move |roots, version| {
                    for r in &roots {
                        watcher.watch_project(r);
                    }
                    skills.set_workspace_roots(&roots);
                    rules.set_workspace_roots(&roots);
                    updated.store(version, Ordering::Release);
                }),
            )
            .await?;
        self.watcher.start_background_loop(host.clone());

        // 5. Isolated HTTP routes `/api/v1/p/agistack.skills-rules/*`.
        self.register_routes(host, is_cloud, revision)?;
        Ok(())
    }
}

impl SkillsRulesPlugin {
    fn register_routes(
        &self,
        host: &ScopedHostApi,
        is_cloud: bool,
        revision: Arc<AtomicU32>,
    ) -> RuntimeResult<()> {
        // GET /skills
        {
            let skills = self.skills.clone();
            let access = self.access.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            let version = revision.clone();
            let mounts = self.mounts.clone();
            let hub = self.hub.clone();
            host.routes_register(
                "GET",
                "/skills",
                route_handler(move |req| {
                    let s = skills.clone();
                    let mounts = mounts.clone();
                    let hub = hub.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    let access = access.clone();
                    let revision = version.load(Ordering::Acquire);
                    async move {
                        let roots = if let Some(sid) = req.query_param("session_id") {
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
                                Ok(roots) => roots,
                                Err(resp) => return resp,
                            }
                        } else if let Some(raw) = req.query_param("selection") {
                            match preview_folders(&api, &req.principal, raw).await {
                                Ok(roots) => roots,
                                Err(err) => return err,
                            }
                        } else {
                            catalog.workspace_roots()
                        };
                        let (view, _) = Self::materialize_for_principal(
                            &api,
                            &s,
                            &mounts,
                            &hub,
                            &req.principal,
                            &roots,
                            is_cloud,
                        )
                        .await;
                        view.page(&req, revision)
                    }
                }),
            )?;
        }

        // POST /skills (create/edit workspace skill)
        {
            let skills = self.skills.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            let mounts = self.mounts.clone();
            let hub = self.hub.clone();
            let watcher = self.watcher.clone();
            host.routes_register(
                "POST",
                "/skills",
                route_handler(move |req| {
                    let s = skills.clone();
                    let catalog = catalog.clone();
                    let api = api.clone();
                    let mounts = mounts.clone();
                    let hub = hub.clone();
                    let watcher = watcher.clone();
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: editing host workspace skills requires platform superadmin in cloud profile",
                            );
                        }
                        let body: UpsertSkillRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let roots = catalog.workspace_roots();
                        let Some(primary) = roots.first() else {
                            return PluginHttpResponse::error(
                                400,
                                "no workspace folder available to save skill",
                            );
                        };
                        let tenant_ov = s
                            .overrides
                            .load_for_tenant(&api, &req.principal.tenant_id)
                            .await;
                        if let Some(expected) = body.expected_revision {
                            if expected != tenant_ov.revision {
                                return PluginHttpResponse::error(
                                    409,
                                    format!(
                                        "skill revision conflict: expected {expected}, current {}",
                                        tenant_ov.revision
                                    ),
                                );
                            }
                        }
                        let name = body.name.trim().to_string();
                        if let Err((code, msg)) =
                            SkillCatalog::upsert_workspace_skill(primary, &name, &body.content)
                        {
                            return PluginHttpResponse::error(code, msg);
                        }
                        watcher.bump_generation();
                        s.reload();
                        let _ = api
                            .events_publish(
                                &req.principal,
                                TOPIC_SKILLS_CHANGED,
                                json!({ "reason": "upserted", "name": name }),
                            )
                            .await;
                        let (view, rev) = Self::materialize_for_principal(
                            &api,
                            &s,
                            &mounts,
                            &hub,
                            &req.principal,
                            &roots,
                            is_cloud,
                        )
                        .await;
                        match view.load_detail(&name, rev) {
                            Some(detail) => PluginHttpResponse::ok_json(&detail),
                            None => PluginHttpResponse::error(500, "failed to load saved skill"),
                        }
                    }
                }),
            )?;
        }

        // GET /skills/{name}
        {
            let skills = self.skills.clone();
            let access = self.access.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            let mounts = self.mounts.clone();
            let hub = self.hub.clone();
            host.routes_register(
                "GET",
                "/skills/{name}",
                route_handler(move |req| {
                    let s = skills.clone();
                    let access = access.clone();
                    let catalog = catalog.clone();
                    let api = api.clone();
                    let mounts = mounts.clone();
                    let hub = hub.clone();
                    async move {
                        let name = req.param("name").unwrap_or("").to_string();
                        let roots = if let Some(sid) = req.query_param("session_id") {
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
                                Ok(roots) => roots,
                                Err(resp) => return resp,
                            }
                        } else {
                            catalog.workspace_roots()
                        };
                        let (view, rev) = Self::materialize_for_principal(
                            &api,
                            &s,
                            &mounts,
                            &hub,
                            &req.principal,
                            &roots,
                            is_cloud,
                        )
                        .await;
                        let Some(rec) = view.get_record(&name) else {
                            return PluginHttpResponse::error(
                                404,
                                format!("unknown skill '{name}'"),
                            );
                        };
                        if let SkillOrigin::DynamicProvider { provider_key } = &rec.origin {
                            let content = hub
                                .load_from_provider(&api, &req.principal, provider_key, &name)
                                .await
                                .map(|d| d.content)
                                .unwrap_or_default();
                            return PluginHttpResponse::ok_json(&SkillDetailDto {
                                summary: rec.summary,
                                content,
                                revision: rev,
                                editable: false,
                            });
                        }
                        match view.load_detail(&name, rev) {
                            Some(detail) => PluginHttpResponse::ok_json(&detail),
                            None => {
                                PluginHttpResponse::error(404, format!("unknown skill '{name}'"))
                            }
                        }
                    }
                }),
            )?;
        }

        // PUT /skills/{name} — persists per-tenant toggle & returns FULL SkillSummaryDto!
        {
            let skills = self.skills.clone();
            let api = host.clone();
            let mounts = self.mounts.clone();
            let catalog = self.rules.clone();
            let hub = self.hub.clone();
            host.routes_register(
                "PUT",
                "/skills/{name}",
                route_handler(move |req| {
                    let s = skills.clone();
                    let mounts = mounts.clone();
                    let hub = hub.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    async move {
                        if is_cloud && !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: toggling host workspace skills requires platform superadmin in cloud profile",
                            );
                        }
                        let name = req.param("name").unwrap_or("").to_string();
                        let body: ToggleSkillRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let roots = catalog.workspace_roots();
                        let (before, _) = Self::materialize_for_principal(
                            &api,
                            &s,
                            &mounts,
                            &hub,
                            &req.principal,
                            &roots,
                            is_cloud,
                        )
                        .await;
                        if before.get_record(&name).is_none() {
                            return PluginHttpResponse::error(
                                404,
                                format!("unknown skill '{name}'"),
                            );
                        }
                        match s
                            .overrides
                            .set_override(
                                &api,
                                &req.principal.tenant_id,
                                &name,
                                body.enabled,
                                body.expected_revision,
                            )
                            .await
                        {
                            Ok(next_rev) => {
                                let _ = api
                                    .events_publish(
                                        &req.principal,
                                        TOPIC_SKILLS_CHANGED,
                                        json!({
                                            "reason": "toggle",
                                            "name": name,
                                            "enabled": body.enabled,
                                            "revision": next_rev,
                                        }),
                                    )
                                    .await;
                                let (after, _) = Self::materialize_for_principal(
                                    &api,
                                    &s,
                                    &mounts,
                                    &hub,
                                    &req.principal,
                                    &roots,
                                    is_cloud,
                                )
                                .await;
                                match after.get_record(&name) {
                                    Some(rec) => PluginHttpResponse::ok_json(&rec.summary),
                                    None => PluginHttpResponse::error(404, format!("unknown skill '{name}'")),
                                }
                            }
                            Err(OverrideError::StaleProvider) => {
                                PluginHttpResponse::error(409, "skill provider changed")
                            }
                            Err(OverrideError::RevisionConflict { current }) => {
                                PluginHttpResponse::error(
                                    409,
                                    format!("skill revision conflict: current revision is {current}"),
                                )
                            }
                            Err(OverrideError::Storage(msg)) => {
                                PluginHttpResponse::error(500, format!("failed to persist toggle: {msg}"))
                            }
                        }
                    }
                }),
            )?;
        }

        // GET /rules
        {
            let rules = self.rules.clone();
            let access = self.access.clone();
            let catalog = self.rules.clone();
            let api = host.clone();
            let version = revision.clone();
            let mounts = self.mounts.clone();
            host.routes_register(
                "GET",
                "/rules",
                route_handler(move |req| {
                    let r = rules.clone();
                    let mounts = mounts.clone();
                    let api = api.clone();
                    let catalog = catalog.clone();
                    let access = access.clone();
                    let revision = version.load(Ordering::Acquire);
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
                                Ok(roots) => mounts.rules(&api, &r, &roots).page(&req, revision),
                                Err(resp) => resp,
                            }
                        } else {
                            mounts
                                .rules(&api, &r, &catalog.workspace_roots())
                                .page(&req, revision)
                        }
                    }
                }),
            )?;
        }

        // POST /reload
        {
            let skills = self.skills.clone();
            let rules = self.rules.clone();
            let access = self.access.clone();
            let api = host.clone();
            let mounts = self.mounts.clone();
            let hub = self.hub.clone();
            let watcher = self.watcher.clone();
            host.routes_register(
                "POST",
                "/reload",
                route_handler(move |req| {
                    let s = skills.clone();
                    let r = rules.clone();
                    let access = access.clone();
                    let api = api.clone();
                    let mounts = mounts.clone();
                    let hub = hub.clone();
                    let watcher = watcher.clone();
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
                            body.root
                                .into_iter()
                                .filter(|root| !root.trim().is_empty())
                                .collect()
                        } else {
                            body.roots
                        };
                        if !raw_roots.is_empty() {
                            let roots = match access.validated_folders(&raw_roots) {
                                Ok(roots) => roots,
                                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                            };
                            if r.workspace_roots() != roots {
                                return PluginHttpResponse::error(
                                    409,
                                    "workspace must be switched through dev-workspace",
                                );
                            }
                        }
                        let roots = r.workspace_roots();
                        watcher.bump_generation();
                        let (view, _) = Self::materialize_for_principal(
                            &api,
                            &s,
                            &mounts,
                            &hub,
                            &req.principal,
                            &roots,
                            is_cloud,
                        )
                        .await;
                        let _ = api
                            .events_publish(
                                &req.principal,
                                TOPIC_SKILLS_CHANGED,
                                json!({ "reason": "reload" }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&json!({
                            "skills_count": view.list().len(),
                            "rules_count": mounts.rules(&api, &r, &roots).list().len(),
                        }))
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct SkillsRulesFactory {
    overrides: SkillOverrides,
    mounts: Mounts,
    hub: DynamicSkillHub,
    access: Arc<dyn WorkspaceAccess>,
    workspace_root: PathBuf,
}

impl SkillsRulesFactory {
    pub fn new(workspace_root: PathBuf, access: Arc<dyn WorkspaceAccess>) -> Self {
        Self {
            mounts: Mounts::default(),
            overrides: SkillOverrides::default(),
            hub: DynamicSkillHub::default(),
            workspace_root,
            access,
        }
    }
}

impl PluginFactory for SkillsRulesFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn manifest(&self) -> PluginManifestV2 {
        SkillsRulesPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin = SkillsRulesPlugin::new(self.workspace_root.clone(), self.access.clone());
        plugin.mounts = self.mounts.clone();
        plugin.skills.overrides = self.overrides.clone();
        plugin.hub = self.hub.clone();
        Arc::new(plugin)
    }
}

/// Preview only the directories the desktop workspace owner has authenticated.
async fn preview_folders(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    raw: &str,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    use agistack_dev_workspace_contracts::{DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_SNAPSHOT};
    let denied = || PluginHttpResponse::error(403, "workspace selection unavailable");
    if !matches!(host.runtime_profile(), "desktop" | "test")
        || principal.tenant_id != "default"
        || !principal.is_platform_superadmin()
        || host
            .check_principal_permission(principal, "agistack.dev-workspace:read")
            .is_err()
    {
        return Err(denied());
    }
    let selection: agistack_core::agent::session::SessionWorkspaceBinding =
        serde_json::from_str(raw)
            .map_err(|_| PluginHttpResponse::error(400, "invalid workspace selection"))?;
    let mut result = host
        .events_request_to(
            principal,
            DEV_WORKSPACE_PLUGIN_ID,
            TOPIC_WORKSPACE_SNAPSHOT,
            json!({"selection":selection}),
        )
        .await
        .map_err(|_| denied())?;
    let binding: agistack_core::agent::session::SessionWorkspaceBinding =
        serde_json::from_value(result["binding"].take()).map_err(|_| denied())?;
    if binding.workspace_id != selection.workspace_id
        || binding.revision != selection.revision
        || binding.folders.is_empty()
        || binding.folders.len() != selection.folders.len()
        || binding
            .folders
            .iter()
            .zip(&selection.folders)
            .any(|(a, b)| a.source_root != b.source_root || a.path != b.path)
    {
        return Err(denied());
    }
    Ok(binding
        .folders
        .into_iter()
        .map(|f| PathBuf::from(f.path))
        .collect())
}
