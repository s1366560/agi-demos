//! Zero-privilege `agistack.dev-workspace` plugin:
//! Multi-folder workspace switcher, file browser, Git worktrees, and live PTY terminals
//! (HTTP + WebSocket via `HostWsRegistry`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_api::state::HostWsRegistry;
use agistack_harness::event_contracts::{TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED};
use agistack_harness::{list_workspace_files_multi, TerminalManager, WorktreeService};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventPublishSpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer, PluginUiViewSpec, RouteAuthMode,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use axum::extract::ws::Message as WsMessage;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};

use super::dev_workspace_fs::{
    create_directory, list_directory, read_workspace_file_content_in_roots, workspace_folder_labels,
};
use super::dev_workspace_registry::{validate_and_canonicalize_folder, WorkspaceRegistryState};

pub const DEV_WORKSPACE_PLUGIN_ID: &str = "agistack.dev-workspace";

pub struct DevWorkspacePlugin {
    state: Arc<RwLock<WorkspaceRegistryState>>,
    worktrees: WorktreeService,
    terminals: TerminalManager,
    ws_registry: HostWsRegistry,
}

impl DevWorkspacePlugin {
    pub fn new_with_workspaces(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
        ws_registry: HostWsRegistry,
    ) -> Self {
        let registry =
            WorkspaceRegistryState::new(workspace_root, initial_recent, initial_workspaces);
        let primary = registry.current_root.clone();
        let active_roots = registry.active_roots();
        let terminals = TerminalManager::new(primary.clone());
        terminals.set_workspace_roots(active_roots);
        Self {
            state: Arc::new(RwLock::new(registry)),
            worktrees: WorktreeService::new(primary),
            terminals,
            ws_registry,
        }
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
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "terminal".into(),
            title: "Terminals".into(),
            description: "Embedded PTY shells, Git worktrees, and workspace switcher".into(),
            icon: "terminal".into(),
            nav_group: "workspace".into(),
            order: 30,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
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
            let st = Arc::clone(&self.state);
            let wt = self.worktrees.clone();
            let tm = self.terminals.clone();
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/switch",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let worktrees = wt.clone();
                    let terminals = tm.clone();
                    let host_c = h.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let raw = body.get("path").and_then(Value::as_str).unwrap_or("");
                        let canon = match validate_and_canonicalize_folder(raw) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let explicit_folders =
                            if let Some(arr) = body.get("folders").and_then(Value::as_array) {
                                let mut parsed = Vec::new();
                                for item in arr {
                                    if let Some(raw_f) = item.as_str() {
                                        match validate_and_canonicalize_folder(raw_f) {
                                            Ok(p) => {
                                                if !parsed.contains(&p) {
                                                    parsed.push(p);
                                                }
                                            }
                                            Err((code, msg)) => {
                                                return PluginHttpResponse::error(code, msg)
                                            }
                                        }
                                    }
                                }
                                Some(parsed)
                            } else {
                                None
                            };

                        let (dto, persist_val, root_str, roots_vec, roots_paths) = {
                            let Ok(mut g) = s.write() else {
                                return PluginHttpResponse::error(500, "workspace lock poisoned");
                            };
                            g.switch_workspace(canon.clone(), explicit_folders);
                            (
                                g.snapshot_dto(),
                                g.persist_json(),
                                g.current_key(),
                                g.active_root_strings(),
                                g.active_roots(),
                            )
                        };

                        worktrees.set_workspace_root(&roots_paths[0]);
                        terminals.set_workspace_roots(roots_paths);
                        if let Err(err) = host_c
                            .storage_set(&req.principal.tenant_id, "workspaces", persist_val)
                            .await
                        {
                            tracing::warn!(error = %err, "failed to persist workspaces");
                        }
                        let _ = host_c
                            .events_publish(
                                &req.principal,
                                TOPIC_WORKSPACE_SWITCHED,
                                json!({ "root": root_str, "roots": roots_vec }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&dto)
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            let wt = self.worktrees.clone();
            let tm = self.terminals.clone();
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/folders",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let worktrees = wt.clone();
                    let terminals = tm.clone();
                    let host_c = h.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let raw = body.get("path").and_then(Value::as_str).unwrap_or("");
                        let canon = match validate_and_canonicalize_folder(raw) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let target_ws = body.get("workspace_root").and_then(Value::as_str);
                        let make_primary = body
                            .get("make_primary")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                        let (is_active, dto, persist_val, root_str, roots_vec, roots_paths) = {
                            let Ok(mut g) = s.write() else {
                                return PluginHttpResponse::error(500, "workspace lock poisoned");
                            };
                            let active = match g.add_folder(target_ws, canon, make_primary) {
                                Ok(a) => a,
                                Err(msg) => return PluginHttpResponse::error(400, msg),
                            };
                            (
                                active,
                                g.snapshot_dto(),
                                g.persist_json(),
                                g.current_key(),
                                g.active_root_strings(),
                                g.active_roots(),
                            )
                        };

                        if is_active {
                            worktrees.set_workspace_root(&roots_paths[0]);
                            terminals.set_workspace_roots(roots_paths);
                        }
                        if let Err(err) = host_c
                            .storage_set(&req.principal.tenant_id, "workspaces", persist_val)
                            .await
                        {
                            tracing::warn!(error = %err, "failed to persist workspace folders");
                        }
                        if is_active {
                            if let Err(err) = host_c
                                .events_publish(
                                    &req.principal,
                                    TOPIC_WORKSPACE_SWITCHED,
                                    json!({ "root": root_str, "roots": roots_vec }),
                                )
                                .await
                            {
                                tracing::warn!(error = %err, "failed to publish workspace.switched after adding folder");
                            }
                        }
                        PluginHttpResponse::ok_json(&dto)
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            let wt = self.worktrees.clone();
            let tm = self.terminals.clone();
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/workspace/folders",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let worktrees = wt.clone();
                    let terminals = tm.clone();
                    let host_c = h.clone();
                    async move {
                        let target_folder =
                            req.query_param("path").unwrap_or("").trim().to_string();
                        if target_folder.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let target_ws = req.query_param("workspace_root").map(str::to_string);

                        let (is_active, dto, persist_val, root_str, roots_vec, roots_paths) = {
                            let Ok(mut g) = s.write() else {
                                return PluginHttpResponse::error(500, "workspace lock poisoned");
                            };
                            let active = match g.remove_folder(target_ws.as_deref(), &target_folder)
                            {
                                Ok(a) => a,
                                Err(msg) => return PluginHttpResponse::error(400, msg),
                            };
                            (
                                active,
                                g.snapshot_dto(),
                                g.persist_json(),
                                g.current_key(),
                                g.active_root_strings(),
                                g.active_roots(),
                            )
                        };

                        if is_active {
                            worktrees.set_workspace_root(&roots_paths[0]);
                            terminals.set_workspace_roots(roots_paths);
                        }
                        let _ = host_c
                            .storage_set(&req.principal.tenant_id, "workspaces", persist_val)
                            .await;
                        if is_active {
                            let _ = host_c
                                .events_publish(
                                    &req.principal,
                                    TOPIC_WORKSPACE_SWITCHED,
                                    json!({ "root": root_str, "roots": roots_vec }),
                                )
                                .await;
                        }
                        PluginHttpResponse::ok_json(&dto)
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            let wt = self.worktrees.clone();
            let tm = self.terminals.clone();
            let h = host.clone();
            host.routes_register(
                "PUT",
                "/workspace/folders",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let worktrees = wt.clone();
                    let terminals = tm.clone();
                    let host_c = h.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Some(arr) = body.get("folders").and_then(Value::as_array) else {
                            return PluginHttpResponse::error(400, "folders array is required");
                        };
                        let mut validated = Vec::new();
                        for item in arr {
                            let Some(raw) = item.as_str() else {
                                return PluginHttpResponse::error(
                                    400,
                                    "every folder entry must be a string path",
                                );
                            };
                            match validate_and_canonicalize_folder(raw) {
                                Ok(p) => {
                                    if !validated.contains(&p) {
                                        validated.push(p);
                                    }
                                }
                                Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                            }
                        }
                        if validated.is_empty() {
                            return PluginHttpResponse::error(
                                400,
                                "workspace must contain at least one folder",
                            );
                        }
                        let target_ws = body.get("workspace_root").and_then(Value::as_str);

                        let (is_active, dto, persist_val, root_str, roots_vec, roots_paths) = {
                            let Ok(mut g) = s.write() else {
                                return PluginHttpResponse::error(500, "workspace lock poisoned");
                            };
                            let active = match g.replace_folders(target_ws, validated) {
                                Ok(a) => a,
                                Err(msg) => return PluginHttpResponse::error(400, msg),
                            };
                            (
                                active,
                                g.snapshot_dto(),
                                g.persist_json(),
                                g.current_key(),
                                g.active_root_strings(),
                                g.active_roots(),
                            )
                        };

                        if is_active {
                            worktrees.set_workspace_root(&roots_paths[0]);
                            terminals.set_workspace_roots(roots_paths);
                        }
                        let _ = host_c
                            .storage_set(&req.principal.tenant_id, "workspaces", persist_val)
                            .await;
                        if is_active {
                            let _ = host_c
                                .events_publish(
                                    &req.principal,
                                    TOPIC_WORKSPACE_SWITCHED,
                                    json!({ "root": root_str, "roots": roots_vec }),
                                )
                                .await;
                        }
                        PluginHttpResponse::ok_json(&dto)
                    }
                }),
            )?;
        }
        {
            let st = Arc::clone(&self.state);
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/workspace/recent",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let host_c = h.clone();
                    async move {
                        let target = req.query_param("path").unwrap_or("").trim().to_string();
                        if target.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let (dto, persist_val) = {
                            let Ok(mut g) = s.write() else {
                                return PluginHttpResponse::error(500, "workspace lock poisoned");
                            };
                            g.remove_recent(&target);
                            (g.snapshot_dto(), g.persist_json())
                        };
                        let _ = host_c
                            .storage_set(&req.principal.tenant_id, "workspaces", persist_val)
                            .await;
                        PluginHttpResponse::ok_json(&dto)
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
                        let (cur, roots) = s
                            .read()
                            .map(|g| (g.current_key(), g.active_root_strings()))
                            .unwrap_or_else(|_| (".".into(), vec![".".into()]));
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
                        let roots = s
                            .read()
                            .map(|g| g.active_roots())
                            .unwrap_or_else(|_| vec![PathBuf::from(".")]);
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
                        let roots = s
                            .read()
                            .map(|g| g.active_roots())
                            .unwrap_or_else(|_| vec![PathBuf::from(".")]);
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
                        let ws = s
                            .read()
                            .map(|g| g.current_root.clone())
                            .unwrap_or_else(|_| PathBuf::from("."));
                        match list_directory(path, &ws, show_hidden) {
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
                    let body = match req.json_value() {
                        Ok(v) => v,
                        Err(e) => return PluginHttpResponse::error(400, e),
                    };
                    let parent = body.get("parent").and_then(Value::as_str).unwrap_or("");
                    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
                    match create_directory(parent, name) {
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
                        match svc.list() {
                            Ok(list) => PluginHttpResponse::ok_json(&list),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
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
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let branch = body.get("branch").and_then(Value::as_str).unwrap_or("");
                        let dir_name = body
                            .get("dir_name")
                            .or_else(|| body.get("path"))
                            .and_then(Value::as_str)
                            .unwrap_or(branch);
                        match svc.create(branch, dir_name) {
                            Ok(info) => PluginHttpResponse::ok_json(&info),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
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
                        let path = req.query_param("path").unwrap_or("").trim();
                        if path.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let out = std::process::Command::new("git")
                            .args(["worktree", "remove", "--force", "--", path])
                            .current_dir(svc.workspace_root())
                            .output();
                        match out {
                            Ok(o) if o.status.success() => {
                                PluginHttpResponse::ok_json(&json!({ "removed": path }))
                            }
                            Ok(o) => PluginHttpResponse::error(
                                400,
                                String::from_utf8_lossy(&o.stderr).trim(),
                            ),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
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
                        let body = req.json_value().unwrap_or_else(|_| json!({}));
                        let cwd = body.get("cwd").and_then(Value::as_str);
                        let cols = body.get("cols").and_then(Value::as_u64).unwrap_or(100) as u16;
                        let rows = body.get("rows").and_then(Value::as_u64).unwrap_or(28) as u16;
                        match t.spawn(cwd, cols, rows) {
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

        // Register dynamic WebSocket PTY bridge at `/api/v1/p/agistack.dev-workspace/ws/terminals/{id}`
        {
            let tm = self.terminals.clone();
            self.ws_registry.register(
                DEV_WORKSPACE_PLUGIN_ID,
                "/terminals/{id}",
                RouteAuthMode::Required,
                Some(format!("{DEV_WORKSPACE_PLUGIN_ID}:exec")),
                Arc::new(move |socket, params, _principal| {
                    let terminals = tm.clone();
                    Box::pin(async move {
                        let tid = params.get("id").cloned().unwrap_or_default();
                        let Some((scrollback, mut rx)) = terminals.subscribe(&tid) else {
                            return;
                        };
                        let (mut ws_tx, mut ws_rx) = socket.split();
                        if !scrollback.is_empty() {
                            let text = String::from_utf8_lossy(&scrollback).into_owned();
                            let _ = ws_tx
                                .send(WsMessage::Text(
                                    json!({ "type": "output", "data": text }).to_string().into(),
                                ))
                                .await;
                        }
                        let writer = tokio::spawn(async move {
                            while let Ok(chunk) = rx.recv().await {
                                let text = String::from_utf8_lossy(&chunk).into_owned();
                                if ws_tx
                                    .send(WsMessage::Text(
                                        json!({ "type": "output", "data": text })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });
                        while let Some(Ok(msg)) = ws_rx.next().await {
                            if let WsMessage::Text(raw) = msg {
                                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                                    match v.get("type").and_then(Value::as_str) {
                                        Some("input") => {
                                            if let Some(data) =
                                                v.get("data").and_then(Value::as_str)
                                            {
                                                let _ =
                                                    terminals.write_input(&tid, data.as_bytes());
                                            }
                                        }
                                        Some("resize") => {
                                            let c = v
                                                .get("cols")
                                                .and_then(Value::as_u64)
                                                .unwrap_or(100)
                                                as u16;
                                            let r =
                                                v.get("rows").and_then(Value::as_u64).unwrap_or(28)
                                                    as u16;
                                            let _ = terminals.resize(&tid, c, r);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        writer.abort();
                    })
                }),
                host.effects(),
            );
        }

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
    ws_registry: HostWsRegistry,
}

impl DevWorkspaceFactory {
    pub fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        initial_workspaces: BTreeMap<String, Vec<String>>,
        ws_registry: HostWsRegistry,
    ) -> Self {
        Self {
            workspace_root,
            initial_recent,
            initial_workspaces,
            ws_registry,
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
            self.ws_registry.clone(),
        ))
    }
}
