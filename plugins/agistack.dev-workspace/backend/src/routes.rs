//! The seven desktop workspace routes share the registry and mutation lock
//! used by file operations, deliverable review and terminal creation.
mod review;
mod snapshot;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_dev_workspace_contracts::{
    AddWorkspaceFolderRequest, SwitchWorkspaceRequest, UpdateWorkspaceFoldersRequest,
    WorkspaceReloadNotificationDto, TOPIC_WORKSPACE_RELOAD,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};

use crate::{validated_folders, WorkspaceFolderPort, WorkspaceRegistryState};

/// Workspace state can redirect a terminal's roots, but has no access to
/// terminal creation, process handles, command execution or a network client.
#[derive(Clone)]
pub struct WorkspaceRoutes<P: WorkspaceFolderPort> {
    state: Arc<RwLock<WorkspaceRegistryState<P>>>,
    mutations: Arc<tokio::sync::Mutex<()>>,
    set_terminal_roots: Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>,
}

impl<P: WorkspaceFolderPort> WorkspaceRoutes<P> {
    pub fn new(
        state: Arc<RwLock<WorkspaceRegistryState<P>>>,
        mutations: Arc<tokio::sync::Mutex<()>>,
        set_terminal_roots: impl Fn(Vec<PathBuf>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            state,
            mutations,
            set_terminal_roots: Arc::new(set_terminal_roots),
        }
    }

    pub async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.restore(host).await?;
        self.bind_review(host)?;
        self.register(host)
    }

    fn register(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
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
                        let canon = match P::resolve(&body.path) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let explicit_folders = match body
                            .folders
                            .as_deref()
                            .map(validated_folders::<P>)
                            .transpose()
                        {
                            Ok(roots) => roots,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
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
                        let canon = match P::resolve(&body.path) {
                            Ok(p) => p,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let target_ws = body.workspace_root.as_deref();
                        let make_primary = body.make_primary.unwrap_or(false);
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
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
                            .update_workspace(
                                &host_c,
                                &req.principal,
                                req.query_param("revision").map(|s| s.parse().unwrap_or(0)),
                                |g| g.remove_folder(target_ws, target_folder),
                            )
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
                        let validated = match validated_folders::<P>(&body.folders) {
                            Ok(roots) => roots,
                            Err((code, msg)) => return PluginHttpResponse::error(code, msg),
                        };
                        let target_ws = body.workspace_root.as_deref();
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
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
                            .update_workspace(
                                &host_c,
                                &req.principal,
                                req.query_param("revision").map(|s| s.parse().unwrap_or(0)),
                                |g| {
                                    g.remove_recent(target);
                                    Ok(false)
                                },
                            )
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
                        // Build both the response and notification from one revision.
                        // No registry read guard spans event dispatch.
                        let state = match s.read() {
                            Ok(state) => state.clone(),
                            Err(_) => {
                                return PluginHttpResponse::error(500, "workspace lock poisoned")
                            }
                        };
                        if let Err(resp) = validated_mounts::<P>(state.active_roots()) {
                            return resp;
                        }
                        let payload = state.event_payload();
                        let delivered = host_c
                            .events_publish(&req.principal, TOPIC_WORKSPACE_RELOAD, payload)
                            .await
                            .unwrap_or(0);
                        PluginHttpResponse::ok_json(&WorkspaceReloadNotificationDto {
                            root: state.current_key(),
                            roots: state.active_root_strings(),
                            notified: delivered,
                        })
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub fn checked_roots<P: WorkspaceFolderPort>(
    state: &RwLock<WorkspaceRegistryState<P>>,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    let roots = state
        .read()
        .map_err(|_| PluginHttpResponse::error(500, "workspace lock poisoned"))?
        .active_roots();
    validated_mounts::<P>(roots)
}

fn validated_mounts<P: WorkspaceFolderPort>(
    roots: Vec<PathBuf>,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    for root in &roots {
        P::mounted(root).map_err(|msg| PluginHttpResponse::error(403, msg))?;
    }
    Ok(roots)
}
