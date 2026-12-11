//! Zero-privilege `agistack.dev-workspace` plugin:
//! Multi-workspace switcher, file browser, Git worktrees, and live PTY terminals
//! (HTTP + WebSocket via `HostWsRegistry`).

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_api::state::HostWsRegistry;
use agistack_harness::event_contracts::{TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED};
use agistack_harness::{list_workspace_files, TerminalManager, WorktreeService};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventPublishSpec, PluginHttpResponse, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginUiCommandSpec, PluginUiRenderer, PluginUiViewSpec, RouteAuthMode,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use axum::extract::ws::Message as WsMessage;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};

pub const DEV_WORKSPACE_PLUGIN_ID: &str = "agistack.dev-workspace";

pub struct DevWorkspacePlugin {
    current_root: Arc<RwLock<PathBuf>>,
    recent: Arc<RwLock<Vec<String>>>,
    worktrees: WorktreeService,
    terminals: TerminalManager,
    ws_registry: HostWsRegistry,
}

impl DevWorkspacePlugin {
    pub fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        ws_registry: HostWsRegistry,
    ) -> Self {
        let canon = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.clone());
        let root_str = canon.to_string_lossy().into_owned();
        let mut rec = initial_recent;
        rec.retain(|p| p != &root_str);
        rec.insert(0, root_str);
        rec.truncate(12);
        Self {
            current_root: Arc::new(RwLock::new(canon.clone())),
            recent: Arc::new(RwLock::new(rec)),
            worktrees: WorktreeService::new(canon.clone()),
            terminals: TerminalManager::new(canon),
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
            "Multi-workspace switcher, file browser, Git worktrees, and live PTY terminals.".into();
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
                description: "Switch workspace root, create folders, and manage Git worktrees"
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
                description: "Emitted when user switches active workspace root".into(),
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
                "Inspect active workspace root and recent paths",
            ),
            route(
                "POST",
                "/workspace/switch",
                &perm_write,
                "Switch active workspace root",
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
                "Broadcast workspace reload event",
            ),
            route(
                "GET",
                "/files",
                &perm_read,
                "List files inside the active workspace",
            ),
            route(
                "GET",
                "/files/content",
                &perm_read,
                "Read bounded UTF-8 file content strictly inside active workspace",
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
        if host.runtime_profile().eq_ignore_ascii_case("cloud") {
            return Err(RuntimeError::PermissionDenied {
                plugin: DEV_WORKSPACE_PLUGIN_ID.into(),
                capability: "profile:cloud:dev-workspace".into(),
                reason: "agistack.dev-workspace is disabled in cloud profile to protect host filesystem and PTY shells".into(),
            });
        }
        {
            let root = Arc::clone(&self.current_root);
            let recent = Arc::clone(&self.recent);
            host.routes_register(
                "GET",
                "/workspace",
                route_handler(move |_| {
                    let r = Arc::clone(&root);
                    let rec = Arc::clone(&recent);
                    async move {
                        let cur = r
                            .read()
                            .map(|g| g.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| ".".into());
                        let list = rec.read().map(|g| g.clone()).unwrap_or_default();
                        PluginHttpResponse::ok_json(&json!({
                            "current_root": cur,
                            "recent_workspaces": list,
                        }))
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            let recent = Arc::clone(&self.recent);
            let wt = self.worktrees.clone();
            let tm = self.terminals.clone();
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/switch",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    let rec = Arc::clone(&recent);
                    let worktrees = wt.clone();
                    let terminals = tm.clone();
                    let host_c = h.clone();
                    async move {
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let raw = body
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let candidate = PathBuf::from(raw);
                        if !candidate.is_dir() {
                            return PluginHttpResponse::error(
                                400,
                                format!("workspace directory does not exist: {raw}"),
                            );
                        }
                        let canon = match candidate.canonicalize() {
                            Ok(c) => c,
                            Err(e) => {
                                return PluginHttpResponse::error(
                                    400,
                                    format!("failed to resolve workspace path: {e}"),
                                );
                            }
                        };
                        if let Err(err) =
                            super::dev_workspace_fs::validate_workspace_root_allowed(&canon)
                        {
                            return PluginHttpResponse::error(403, err);
                        }
                        let root_str = canon.to_string_lossy().into_owned();
                        if let Ok(mut g) = r.write() {
                            *g = canon.clone();
                        }
                        worktrees.set_workspace_root(&canon);
                        terminals.set_workspace_root(&canon);
                        let recent_list = if let Ok(mut g) = rec.write() {
                            g.retain(|p| p != &root_str);
                            g.insert(0, root_str.clone());
                            g.truncate(12);
                            g.clone()
                        } else {
                            vec![root_str.clone()]
                        };
                        if let Err(err) = host_c
                            .storage_set(
                                &req.principal.tenant_id,
                                "workspaces",
                                json!({ "current_root": root_str, "recent": recent_list }),
                            )
                            .await
                        {
                            tracing::warn!(error = %err, "failed to persist recent workspaces");
                        }
                        let _ = host_c
                            .events_publish(
                                &req.principal,
                                TOPIC_WORKSPACE_SWITCHED,
                                json!({ "root": root_str }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&json!({
                            "current_root": root_str,
                            "recent_workspaces": recent_list,
                        }))
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            let recent = Arc::clone(&self.recent);
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/workspace/recent",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    let rec = Arc::clone(&recent);
                    let host_c = h.clone();
                    async move {
                        let target = req.query_param("path").unwrap_or("").trim().to_string();
                        if target.is_empty() {
                            return PluginHttpResponse::error(400, "missing path query param");
                        }
                        let cur = r
                            .read()
                            .map(|g| g.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| ".".into());
                        let recent_list = if let Ok(mut g) = rec.write() {
                            g.retain(|p| p != &target);
                            g.clone()
                        } else {
                            Vec::new()
                        };
                        let _ = host_c
                            .storage_set(
                                &req.principal.tenant_id,
                                "workspaces",
                                json!({ "current_root": cur, "recent": recent_list }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&json!({
                            "current_root": cur,
                            "recent_workspaces": recent_list,
                        }))
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            let h = host.clone();
            host.routes_register(
                "POST",
                "/workspace/reload",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    let host_c = h.clone();
                    async move {
                        let cur = r
                            .read()
                            .map(|g| g.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| ".".into());
                        let delivered = host_c
                            .events_publish(
                                &req.principal,
                                TOPIC_WORKSPACE_RELOAD,
                                json!({ "root": cur }),
                            )
                            .await
                            .unwrap_or(0);
                        PluginHttpResponse::ok_json(&json!({ "root": cur, "notified": delivered }))
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            host.routes_register(
                "GET",
                "/files",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    async move {
                        let query = req.query_param("q").unwrap_or("");
                        let limit = req
                            .query_param("limit")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(200);
                        let ws = r
                            .read()
                            .map(|g| g.clone())
                            .unwrap_or_else(|_| PathBuf::from("."));
                        PluginHttpResponse::ok_json(&list_workspace_files(&ws, query, limit))
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            host.routes_register(
                "GET",
                "/files/content",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    async move {
                        let target = req.query_param("path").unwrap_or("");
                        let max_bytes = req
                            .query_param("max_bytes")
                            .and_then(|s| s.parse::<usize>().ok());
                        let ws = r
                            .read()
                            .map(|g| g.clone())
                            .unwrap_or_else(|_| PathBuf::from("."));
                        match super::dev_workspace_fs::read_workspace_file_content(
                            &ws, target, max_bytes,
                        ) {
                            Ok(resp) => PluginHttpResponse::ok_json(&resp),
                            Err(msg) => PluginHttpResponse::error(400, msg),
                        }
                    }
                }),
            )?;
        }
        {
            let root = Arc::clone(&self.current_root);
            host.routes_register(
                "GET",
                "/fs/list",
                route_handler(move |req| {
                    let r = Arc::clone(&root);
                    async move {
                        let path = req.query_param("path");
                        let show_hidden =
                            matches!(req.query_param("show_hidden"), Some("1" | "true" | "yes"));
                        let ws = r
                            .read()
                            .map(|g| g.clone())
                            .unwrap_or_else(|_| PathBuf::from("."));
                        match super::dev_workspace_fs::list_directory(path, &ws, show_hidden) {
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
                    match super::dev_workspace_fs::create_directory(parent, name) {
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
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let branch = body
                            .get("branch")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let dir_name = body
                            .get("dir_name")
                            .or_else(|| body.get("path"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| branch.clone());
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
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let cwd = match body.get("cwd") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(s)) => Some(s.as_str()),
                            Some(_) => {
                                return PluginHttpResponse::error(400, "cwd must be a string");
                            }
                        };
                        let ws = t.workspace_root();
                        let validated_cwd =
                            match super::dev_workspace_fs::resolve_and_validate_terminal_cwd(
                                &ws, cwd,
                            ) {
                                Ok(p) => p,
                                Err((status, msg)) => {
                                    return PluginHttpResponse::error(status, msg)
                                }
                            };
                        let cwd_str = validated_cwd.to_string_lossy().into_owned();
                        let cols = body.get("cols").and_then(Value::as_u64).unwrap_or(100) as u16;
                        let rows = body.get("rows").and_then(Value::as_u64).unwrap_or(28) as u16;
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
    ws_registry: HostWsRegistry,
}

impl DevWorkspaceFactory {
    pub fn new(
        workspace_root: PathBuf,
        initial_recent: Vec<String>,
        ws_registry: HostWsRegistry,
    ) -> Self {
        Self {
            workspace_root,
            initial_recent,
            ws_registry,
        }
    }
}

impl PluginFactory for DevWorkspaceFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DevWorkspacePlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DevWorkspacePlugin::new(
            self.workspace_root.clone(),
            self.initial_recent.clone(),
            self.ws_registry.clone(),
        ))
    }
}
