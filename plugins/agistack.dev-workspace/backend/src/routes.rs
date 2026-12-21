//! The seven desktop workspace routes share the registry and mutation lock
//! used by file operations, deliverable review and terminal creation.
mod review;
pub(crate) mod selection;
mod snapshot;
pub(crate) use selection::selection_roots;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_dev_workspace_contracts::{
    AddWorkspaceFolderRequest, SwitchWorkspaceRequest, UpdateWorkspaceFoldersRequest,
    WorkspaceReloadNotificationDto, TOPIC_WORKSPACE_RELOAD,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};

use crate::{WorkspaceFolderPort, WorkspaceRegistryState};

fn registry_error(message: String) -> (u16, String) {
    let status = match message.as_str() {
        "workspace primary conflict" => 409,
        "workspace folder target changed" => 403,
        _ => 400,
    };
    (status, message)
}

/// Workspace state can redirect a terminal's roots, but has no access to
/// terminal creation, process handles, command execution or a network client.
#[derive(Clone)]
pub struct WorkspaceRoutes<P: WorkspaceFolderPort> {
    state: Arc<RwLock<WorkspaceRegistryState<P>>>,
    mutations: Arc<tokio::sync::RwLock<()>>,
    set_terminal_roots: Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>,
}

impl<P: WorkspaceFolderPort> WorkspaceRoutes<P> {
    pub fn new(
        state: Arc<RwLock<WorkspaceRegistryState<P>>>,
        mutations: Arc<tokio::sync::RwLock<()>>,
        set_terminal_roots: impl Fn(Vec<PathBuf>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            state,
            mutations,
            set_terminal_roots: Arc::new(set_terminal_roots),
        }
    }

    pub async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let initial = self
            .state
            .read()
            .map_err(|_| {
                agistack_plugin_sdk::native::RuntimeError::Other("workspace lock poisoned".into())
            })?
            .clone();
        self.activate_with_state(host, Some(initial)).await
    }

    pub(crate) async fn activate_with_state(
        &self,
        host: &ScopedHostApi,
        initial: Option<WorkspaceRegistryState<P>>,
    ) -> RuntimeResult<()> {
        self.restore(host, initial).await?;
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
                        let folders = if let Some(input) = &body.folders {
                            match crate::adapter::select(&host_c, &req.principal, input).await {
                                Ok(folders) => Some(folders),
                                Err(error) => return error,
                            }
                        } else {
                            None
                        };
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
                                let canon = g.resolve_folder(&body.path)?;
                                let explicit_folders = folders
                                    .as_deref()
                                    .map(|folders| g.resolve_folders(folders))
                                    .transpose()?;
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
                        let target_ws = body.workspace_root.as_deref();
                        let make_primary = body.make_primary.unwrap_or(false);
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
                                let canon = g.resolve_folder(&body.path)?;
                                g.add_folder(target_ws, canon, make_primary)
                                    .map_err(registry_error)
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
                                |g| {
                                    g.remove_folder(target_ws, target_folder)
                                        .map_err(registry_error)
                                },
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
                        let folders =
                            match crate::adapter::select(&host_c, &req.principal, &body.folders)
                                .await
                            {
                                Ok(folders) => folders,
                                Err(error) => return error,
                            };
                        let target_ws = body.workspace_root.as_deref();
                        plugin
                            .update_workspace(&host_c, &req.principal, body.revision, |g| {
                                let validated = g.resolve_folders(&folders)?;
                                g.edit_folders(target_ws, validated, body.name.as_deref())
                                    .map_err(registry_error)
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
