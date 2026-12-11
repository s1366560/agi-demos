//! Zero-privilege `agistack.dev-workspace` plugin:
//! Multi-folder workspace switcher, file browser, Git worktrees, and live PTY terminals
//! (HTTP + WebSocket via `ScopedHostApi::ws_register`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_contracts::{
    AddWorkspaceFolderRequest, CreateDirectoryRequest, CreateTerminalRequest,
    CreateWorktreeRequest, SwitchWorkspaceRequest, UpdateWorkspaceFoldersRequest,
};
use agistack_harness::event_contracts::{TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED};
use agistack_harness::{list_workspace_files_multi, TerminalManager, WorktreeService};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventPublishSpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer, PluginUiViewChrome, PluginUiViewSpec,
    RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

use super::dev_workspace_fs::{
    create_directory, list_directory, read_workspace_file_content_in_roots, workspace_folder_labels,
};
use super::dev_workspace_registry::{
    checked_roots, validate_and_canonicalize_folder, validated_folders, WorkspaceRegistryState,
};

pub const DEV_WORKSPACE_PLUGIN_ID: &str = "agistack.dev-workspace";

#[derive(Clone)]
pub struct DevWorkspacePlugin {
    mutations: Arc<tokio::sync::Mutex<()>>,
    state: Arc<RwLock<WorkspaceRegistryState>>,
    worktrees: WorktreeService,
    terminals: TerminalManager,
}

impl DevWorkspacePlugin {
    pub fn new_with_workspaces(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
    ) -> Self {
        let registry =
            WorkspaceRegistryState::new(workspace_root, initial_recent, initial_workspaces);
        let primary = registry.current_root.clone();
        let active_roots = registry.active_roots();
        let terminals = TerminalManager::new(primary.clone());
        terminals.set_workspace_roots(active_roots);
        Self {
            mutations: Arc::new(tokio::sync::Mutex::new(())),
            state: Arc::new(RwLock::new(registry)),
            worktrees: WorktreeService::new(primary),
            terminals,
        }
    }

    // Serialize updates through publication so slow storage cannot reorder
    // root changes observed by the tool, skill, workflow or deliverable plugins.
    async fn update_workspace(
        &self,
        host: &ScopedHostApi,
        principal: &agistack_runtime::PrincipalContext,
        update: impl FnOnce(&mut WorkspaceRegistryState) -> Result<bool, String>,
    ) -> PluginHttpResponse {
        if !principal.is_platform_superadmin() {
            return PluginHttpResponse::error(403, "workspace changes require platform superadmin");
        }
        let _serial = self.mutations.lock().await;
        let mut next = match self.state.read() {
            Ok(state) => state.clone(),
            Err(_) => return PluginHttpResponse::error(500, "workspace lock poisoned"),
        };
        let active = match update(&mut next) {
            Ok(active) => active,
            Err(msg) => return PluginHttpResponse::error(400, msg),
        };
        let roots = next.active_roots();
        if active {
            match validated_folders(&next.active_root_strings()) {
                Ok(canonical) if canonical == roots => (),
                Ok(_) => return PluginHttpResponse::error(403, "workspace folder target changed"),
                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
            }
        }
        if let Err(err) = host
            .storage_set(&principal.tenant_id, "workspaces", next.persist_json())
            .await
        {
            tracing::warn!(tenant = %principal.tenant_id, error = %err, "failed to persist workspaces");
            return PluginHttpResponse::error(500, "failed to persist workspaces");
        }
        let dto = next.snapshot_dto();
        let payload = json!({ "root": next.current_key(), "roots": next.active_root_strings() });
        match self.state.write() {
            Ok(mut state) => *state = next,
            Err(_) => return PluginHttpResponse::error(500, "workspace lock poisoned"),
        }
        if active {
            self.worktrees.set_workspace_root(&roots[0]);
            self.terminals.set_workspace_roots(roots);
            if let Err(err) = host
                .events_publish(principal, TOPIC_WORKSPACE_SWITCHED, payload)
                .await
            {
                tracing::warn!(error = %err, "failed to publish workspace change");
                return PluginHttpResponse::error(503, "workspace change notification failed");
            }
        }
        PluginHttpResponse::ok_json(&dto)
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            DEV_WORKSPACE_PLUGIN_ID,
            "Developer Workspace & Terminals",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Multi-folder workspace switcher, file browser, Git worktrees, and live PTY terminals."
                .into();
        m.category = "developer-tools".into();
        m.provides = vec![
            "capability:dev-workspace".into(),
            "capability:terminals".into(),
        ];
        m.permissions.required = vec![
            format!("event:publish:{TOPIC_WORKSPACE_SWITCHED}"),
            format!("event:publish:{TOPIC_WORKSPACE_RELOAD}"),
            "route:register:/workspace*".into(),
            "route:register:/files*".into(),
            "route:register:/fs/*".into(),
            "route:register:/worktrees*".into(),
            "route:register:/terminals*".into(),
            "storage:kv:self".into(),
            "ui:view".into(),
        ];
        m.permissions.declares = vec![
            agistack_runtime::DeclaredPermission {
                id: format!("{DEV_WORKSPACE_PLUGIN_ID}:read"),
                description: "Inspect workspace files, directories, worktrees, and terminals"
                    .into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            agistack_runtime::DeclaredPermission {
                id: format!("{DEV_WORKSPACE_PLUGIN_ID}:write"),
                description: "Switch workspace root, manage mounted folders, and Git worktrees"
                    .into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
            agistack_runtime::DeclaredPermission {
                id: format!("{DEV_WORKSPACE_PLUGIN_ID}:exec"),
                description: "Spawn and interact with embedded PTY shell terminals".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            },
        ];
        m.events.publishes = vec![
            EventPublishSpec {
                topic: TOPIC_WORKSPACE_SWITCHED.into(),
                description: "Emitted when active workspace root or mounted folders change".into(),
                payload_schema: None,
            },
            EventPublishSpec {
                topic: TOPIC_WORKSPACE_RELOAD.into(),
                description: "Emitted to trigger reload of workspace skills/rules/workflows".into(),
                payload_schema: None,
            },
        ];
        let perm_read = format!("{DEV_WORKSPACE_PLUGIN_ID}:read");
        let perm_write = format!("{DEV_WORKSPACE_PLUGIN_ID}:write");
        let perm_exec = format!("{DEV_WORKSPACE_PLUGIN_ID}:exec");
        let route = |method: &str, path: &str, perm: &str, desc: &str| PluginRouteSpec {
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(perm.into()),
            description: desc.into(),
            request_schema: None,
            response_schema: None,
        };
        m.routes = vec![
            route(
                "GET",
                "/workspace",
                &perm_read,
                "Inspect active workspace folders, primary root, and saved workspaces",
            ),
            route(
                "POST",
                "/workspace/switch",
                &perm_write,
                "Switch active workspace root and optional multi-folder set",
            ),
            route(
                "POST",
                "/workspace/folders",
                &perm_write,
                "Add a folder to the active or target workspace",
            ),
            route(
                "DELETE",
                "/workspace/folders",
                &perm_write,
                "Remove a mounted folder from the active or target workspace",
            ),
            route(
                "PUT",
                "/workspace/folders",
                &perm_write,
                "Reorder or replace folders in the active or target workspace",
            ),
            route(
                "DELETE",
                "/workspace/recent",
                &perm_write,
                "Remove a workspace path from recent workspaces list (non-destructive)",
            ),
            route(
                "POST",
                "/workspace/reload",
                &perm_write,
                "Broadcast workspace reload event across all mounted folders",
            ),
            route(
                "GET",
                "/files",
                &perm_read,
                "List files across all mounted folders in the active workspace",
            ),
            route(
                "GET",
                "/files/content",
                &perm_read,
                "Read bounded UTF-8 file content strictly inside any mounted workspace folder",
            ),
            route(
                "GET",
                "/fs/list",
                &perm_read,
                "List directory entries and project metadata for Miller directory browser",
            ),
            route(
                "POST",
                "/fs/mkdir",
                &perm_write,
                "Create a new subfolder inside an existing directory",
            ),
            route("GET", "/worktrees", &perm_read, "List Git worktrees"),
            route("POST", "/worktrees", &perm_write, "Create a Git worktree"),
            route("DELETE", "/worktrees", &perm_write, "Remove a Git worktree"),
            route("GET", "/terminals", &perm_read, "List active PTY terminals"),
            route("POST", "/terminals", &perm_exec, "Spawn a new PTY terminal"),
            route(
                "DELETE",
                "/terminals/{id}",
                &perm_exec,
                "Close a PTY terminal",
            ),
            route(
                "WS",
                "/terminals/{id}",
                &perm_exec,
                "Stream interactive PTY terminal over WebSocket",
            ),
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "terminal".into(),
            title: "Terminals".into(),
            description: "Embedded PTY shells, Git worktrees, and workspace switcher".into(),
            icon: "terminal".into(),
            nav_group: "workspace".into(),
            order: 30,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.ui.settings_view = Some(PluginUiViewSpec {
            id: "workspace-folders".into(),
            title: "Workspace folders".into(),
            description: "Add, remove and reorder workspace folders.".into(),
            icon: "folder".into(),
            nav_group: "settings".into(),
            order: 30,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        m.settings.category = Some("workspace".into());
        m.settings.schema = Some(json!({"type": "object", "properties": {}}));
        m.ui.commands.push(PluginUiCommandSpec {
            id: "open-terminal".into(),
            title: "Open Terminal & Workspaces".into(),
            keywords: vec![
                "terminal".into(),
                "shell".into(),
                "worktree".into(),
                "workspace".into(),
            ],
            view_id: Some(format!("{DEV_WORKSPACE_PLUGIN_ID}:terminal")),
            event_topic: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for DevWorkspacePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if host.runtime_profile().eq_ignore_ascii_case("cloud") {
            return Err(RuntimeError::PermissionDenied {
                plugin: DEV_WORKSPACE_PLUGIN_ID.into(),
                capability: "profile:cloud:dev-workspace".into(),
                reason: "agistack.dev-workspace is disabled in cloud profile to protect host filesystem and PTY shells".into(),
            });
        }
        {
            let st = Arc::clone(&self.state);
            host.routes_register(
                "GET",
                "/workspace",
                route_handler(move |_| {
                    let s = Arc::clone(&st);
                    async move {
                        let dto = match s.read() {
                            Ok(g) => g.snapshot_dto(),
                            Err(_) => {
                                return PluginHttpResponse::error(500, "workspace lock poisoned")
                            }
                        };
                        PluginHttpResponse::ok_json(&dto)
                    }
                }),
            )?;
        }
        {
            let plugin = self.clone();
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/switch",
                route_handler(move |req| {
                    let plugin = plugin.clone();
                    let host_c = h.clone();
                    async move {
                        let body: SwitchWorkspaceRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let canon = match validate_and_canonicalize_folder(&body.path) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let explicit_folders =
                            match body.folders.as_deref().map(validated_folders).transpose() {
                                Ok(roots) => roots,
                                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                            };
                        plugin
                            .update_workspace(&host_c, &req.principal, |g| {
                                g.switch_workspace(canon, explicit_folders);
                                Ok(true)
                            })
                            .await
                    }
                }),
            )?;
        }
        {
            let plugin = self.clone();
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/folders",
                route_handler(move |req| {
                    let plugin = plugin.clone();
                    let host_c = h.clone();
                    async move {
                        let body: AddWorkspaceFolderRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let canon = match validate_and_canonicalize_folder(&body.path) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let target_ws = body.workspace_root.as_deref();
                        let make_primary = body.make_primary.unwrap_or(false);
                        plugin
                            .update_workspace(&host_c, &req.principal, |g| {
                                g.add_folder(target_ws, canon, make_primary)
                            })
                            .await
                    }
                }),
            )?;
        }
        {
            let plugin = self.clone();
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/workspace/folders",
                route_handler(move |req| {
                    let plugin = plugin.clone();
                    let host_c = h.clone();
                    async move {
                        let target_folder = req.query_param("path").unwrap_or("").trim();
                        if target_folder.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let target_ws = req.query_param("workspace_root");
                        plugin
                            .update_workspace(&host_c, &req.principal, |g| {
                                g.remove_folder(target_ws, target_folder)
                            })
                            .await
                    }
                }),
            )?;
        }
        {
            let plugin = self.clone();
            let h = host.clone();
            host.routes_register(
                "PUT",
                "/workspace/folders",
                route_handler(move |req| {
                    let plugin = plugin.clone();
                    let host_c = h.clone();
                    async move {
                        let body: UpdateWorkspaceFoldersRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let validated = match validated_folders(&body.folders) {
                            Ok(roots) => roots,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let target_ws = body.workspace_root.as_deref();
                        plugin
                            .update_workspace(&host_c, &req.principal, |g| {
                                g.replace_folders(target_ws, validated)
                            })
                            .await
                    }
                }),
            )?;
        }
        {
            let plugin = self.clone();
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/workspace/recent",
                route_handler(move |req| {
                    let plugin = plugin.clone();
                    let host_c = h.clone();
                    async move {
                        let target = req.query_param("path").unwrap_or("").trim();
                        if target.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        plugin
                            .update_workspace(&host_c, &req.principal, |g| {
                                g.remove_recent(target);
                                Ok(false)
                            })
                            .await
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/reload",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let host_c = h.clone();
                    async move {
                        let roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        let cur = &roots[0];
                        let delivered = host_c
                            .events_publish(
                                &req.principal,
                                TOPIC_WORKSPACE_RELOAD,
                                json!({ "root": cur, "roots": roots }),
                            )
                            .await
                            .unwrap_or(0);
                        PluginHttpResponse::ok_json(
                            &json!({ "root": cur, "roots": roots, "notified": delivered }),
                        )
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.routes_register(
                "GET",
                "/files",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    async move {
                        let query = req.query_param("q").unwrap_or("");
                        let limit = req
                            .query_param("limit")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(200);
                        let roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        let labeled = workspace_folder_labels(&roots);
                        PluginHttpResponse::ok_json(&list_workspace_files_multi(
                            &labeled, query, limit,
                        ))
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.routes_register(
                "GET",
                "/files/content",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    async move {
                        let target = req.query_param("path").unwrap_or("");
                        let folder_root = req.query_param("folder_root");
                        let max_bytes = req
                            .query_param("max_bytes")
                            .and_then(|v| v.parse::<usize>().ok());
                        let roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        match read_workspace_file_content_in_roots(
                            &roots,
                            target,
                            folder_root,
                            max_bytes,
                        ) {
                            Ok(resp) => PluginHttpResponse::ok_json(&resp),
                            Err(msg) => PluginHttpResponse::error(400, msg),
                        }
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            host.routes_register(
                "GET",
                "/fs/list",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    async move {
                        let path = req.query_param("path");
                        let show_hidden =
                            matches!(req.query_param("show_hidden"), Some("1" | "true" | "yes"));
                        let roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        match list_directory(path, &roots[0], show_hidden) {
                            Ok(resp) => PluginHttpResponse::ok_json(&resp),
                            Err(msg) => PluginHttpResponse::error(400, msg),
                        }
                    }
                }),
            )?;
        }
        {
            host.routes_register(
                "POST",
                "/fs/mkdir",
                route_handler(move |req| async move {
                    let body: CreateDirectoryRequest = match req.json_body() {
                        Ok(v) => v,
                        Err(e) => return PluginHttpResponse::error(400, e),
                    };
                    match create_directory(&body.parent, &body.name) {
                        Ok(path) => PluginHttpResponse::ok_json(&json!({ "path": path })),
                        Err(msg) => PluginHttpResponse::error(400, msg),
                    }
                }),
            )?;
        }
        {
            let wt = self.worktrees.clone();
            host.routes_register(
                "GET",
                "/worktrees",
                route_handler(move |_| {
                    let svc = wt.clone();
                    async move {
                        match tokio::task::spawn_blocking(move || svc.list()).await {
                            Ok(Ok(list)) => PluginHttpResponse::ok_json(&list),
                            Ok(Err(e)) => PluginHttpResponse::error(500, e.to_string()),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let wt = self.worktrees.clone();
            host.routes_register(
                "POST",
                "/worktrees",
                route_handler(move |req| {
                    let svc = wt.clone();
                    async move {
                        let body: CreateWorktreeRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let branch = body.branch;
                        let dir_name = if body.dir_name.trim().is_empty() {
                            branch.clone()
                        } else {
                            body.dir_name
                        };
                        match tokio::task::spawn_blocking(move || svc.create(&branch, &dir_name))
                            .await
                        {
                            Ok(Ok(info)) => PluginHttpResponse::ok_json(&info),
                            Ok(Err(e)) => PluginHttpResponse::error(400, e.to_string()),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let wt = self.worktrees.clone();
            host.routes_register(
                "DELETE",
                "/worktrees",
                route_handler(move |req| {
                    let svc = wt.clone();
                    async move {
                        let path = req.query_param("path").unwrap_or("").trim().to_string();
                        if path.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let path_for_task = path.clone();
                        match tokio::task::spawn_blocking(move || svc.remove(&path_for_task)).await
                        {
                            Ok(Ok(())) => PluginHttpResponse::ok_json(&json!({ "removed": path })),
                            Ok(Err(e)) => PluginHttpResponse::error(400, e.to_string()),
                            Err(e) => {
                                PluginHttpResponse::error(500, format!("worktree task failed: {e}"))
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let tm = self.terminals.clone();
            host.routes_register(
                "GET",
                "/terminals",
                route_handler(move |_| {
                    let t = tm.clone();
                    async move { PluginHttpResponse::ok_json(&t.list()) }
                }),
            )?;
        }
        {
            let tm = self.terminals.clone();
            host.routes_register(
                "POST",
                "/terminals",
                route_handler(move |req| {
                    let t = tm.clone();
                    async move {
                        let body: CreateTerminalRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let ws = t.workspace_roots();
                        let validated_cwd =
                            match super::dev_workspace_fs::resolve_and_validate_terminal_cwd(
                                &ws,
                                body.cwd.as_deref(),
                            ) {
                                Ok(p) => p,
                                Err((status, msg)) => {
                                    return PluginHttpResponse::error(status, msg)
                                }
                            };
                        let cwd_str = validated_cwd.to_string_lossy().into_owned();
                        let cols = body.cols.unwrap_or(100);
                        let rows = body.rows.unwrap_or(28);
                        match t.spawn(Some(&cwd_str), cols, rows) {
                            Ok(info) => PluginHttpResponse::ok_json(&info),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let tm = self.terminals.clone();
            host.routes_register(
                "DELETE",
                "/terminals/{id}",
                route_handler(move |req| {
                    let t = tm.clone();
                    async move {
                        let id = req.param("id").unwrap_or("");
                        let closed = t.close(id);
                        PluginHttpResponse::ok_json(&json!({ "terminal_id": id, "closed": closed }))
                    }
                }),
            )?;
        }

        // Register transport-agnostic WebSocket PTY bridge via `ScopedHostApi::ws_register`.
        super::dev_workspace_ws::register_terminal_ws_route(host, self.terminals.clone())?;

        // Clean up all PTYs when plugin unloads.
        {
            let tm = self.terminals.clone();
            host.on_dispose_sync(move || {
                for info in tm.list() {
                    tm.close(&info.terminal_id);
                }
            });
        }
        Ok(())
    }
}

pub struct DevWorkspaceFactory {
    workspace_root: PathBuf,
    initial_recent: Vec<String>,
    initial_workspaces: BTreeMap<String, Vec<String>>,
}

impl DevWorkspaceFactory {
    pub fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
    ) -> Self {
        Self {
            workspace_root,
            initial_recent,
            initial_workspaces,
        }
    }
}

impl PluginFactory for DevWorkspaceFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DevWorkspacePlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DevWorkspacePlugin::new_with_workspaces(
            self.workspace_root.clone(),
            self.initial_recent.clone(),
            self.initial_workspaces.clone(),
        ))
    }
}
