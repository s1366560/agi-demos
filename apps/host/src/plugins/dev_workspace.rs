//! Zero-privilege `agistack.dev-workspace` plugin:
//! Multi-folder workspace switcher, file browser, Git worktrees, and live PTY terminals
//! (HTTP + WebSocket via `ScopedHostApi::ws_register`).

mod files;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_contracts::{CreateDirectoryRequest, CreateTerminalRequest, CreateWorktreeRequest};
use agistack_harness::{list_workspace_files_multi, TerminalManager, WorktreeService};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, PluginHttpResponse, PluginManifestV2, RuntimeError, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

use super::dev_workspace_fs::{
    create_directory, list_directory, read_workspace_file_content_in_roots, workspace_folder_labels,
};
use super::dev_workspace_registry::{checked_roots, WorkspaceRegistryState};

pub use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;

#[derive(Clone)]
pub struct DevWorkspacePlugin {
    mutations: Arc<tokio::sync::Mutex<()>>,
    state: Arc<RwLock<WorkspaceRegistryState>>,
    terminals: TerminalManager,
}

impl DevWorkspacePlugin {
    pub fn new(workspace_root: PathBuf) -> Self {
        let registry = WorkspaceRegistryState::new(workspace_root, Vec::new(), Default::default());
        let primary = registry.current_root().to_owned();
        let active_roots = registry.active_roots();
        let terminals = TerminalManager::new(primary);
        terminals.set_workspace_roots(active_roots);
        Self {
            mutations: Arc::new(tokio::sync::Mutex::new(())),
            state: Arc::new(RwLock::new(registry)),
            terminals,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        agistack_dev_workspace::build_manifest()
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for DevWorkspacePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if !super::workspace_sync::dynamic(host) {
            return Err(RuntimeError::PermissionDenied {
                plugin: DEV_WORKSPACE_PLUGIN_ID.into(),
                capability: format!("profile:{}:dev-workspace", host.runtime_profile()),
                reason: "agistack.dev-workspace is disabled outside desktop to protect host filesystem and PTY shells".into(),
            });
        }
        let terminals = self.terminals.clone();
        let workspace = agistack_dev_workspace::WorkspaceRoutes::new(
            Arc::clone(&self.state),
            Arc::clone(&self.mutations),
            move |roots| terminals.set_workspace_roots(roots),
        );
        workspace.activate(host).await?;
        {
            let st = Arc::clone(&self.state);
            let api = host.clone();
            host.routes_register(
                "GET",
                "/files",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let api = api.clone();
                    async move {
                        let query = req.query_param("q").unwrap_or("");
                        let limit = req
                            .query_param("limit")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(200);
                        let mut roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        if let Some(sid) = req.query_param("session_id") {
                            roots = match super::workspace_sync::session_roots(
                                &api,
                                roots,
                                &req.principal,
                                sid,
                                false,
                            )
                            .await
                            {
                                Ok(roots) => roots,
                                Err(resp) => return resp,
                            };
                        }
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
            let api = host.clone();
            host.routes_register(
                "GET",
                "/files/content",
                route_handler(move |req| {
                    let s = Arc::clone(&st);
                    let api = api.clone();
                    async move {
                        let target = req.query_param("path").unwrap_or("");
                        let folder_root = req.query_param("folder_root");
                        let max_bytes = req
                            .query_param("max_bytes")
                            .and_then(|v| v.parse::<usize>().ok());
                        let mut roots = match checked_roots(&s) {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        if let Some(sid) = req.query_param("session_id") {
                            roots = match super::workspace_sync::session_roots(
                                &api,
                                roots,
                                &req.principal,
                                sid,
                                false,
                            )
                            .await
                            {
                                Ok(roots) => roots,
                                Err(resp) => return resp,
                            };
                        }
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
        self.register_files(host)?;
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
            let serial = self.mutations.clone();
            host.routes_register(
                "POST",
                "/terminals",
                route_handler(move |req| {
                    let t = tm.clone();
                    let serial = serial.clone();
                    async move {
                        let _guard = serial.lock().await;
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
}

impl DevWorkspaceFactory {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root: super::dev_workspace_registry::canonicalize_or_keep(&workspace_root),
        }
    }
}

impl PluginFactory for DevWorkspaceFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DevWorkspacePlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DevWorkspacePlugin::new(self.workspace_root.clone()))
    }
}
