//! Zero-privilege `agistack.dev-workspace` plugin:
//! Multi-folder workspace switcher, file browser, Git worktrees, and live PTY terminals
//! (HTTP + WebSocket via `ScopedHostApi::ws_register`).

mod files;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::terminals::TerminalPool;
use crate::DesktopPort;
use agistack_dev_workspace_contracts::{CreateDirectoryRequest, CreateWorktreeRequest};
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::json;

use crate::filesystem::{
    create_directory, list_directory, read_workspace_file_content_in_roots, workspace_folder_labels,
};
use crate::{checked_roots, WorkspaceRegistryState};

pub use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;

#[derive(Clone)]
pub struct DevWorkspacePlugin<P: DesktopPort> {
    initial: Arc<WorkspaceRegistryState<P>>,
    mutations: Arc<tokio::sync::RwLock<()>>,
    state: Arc<RwLock<WorkspaceRegistryState<P>>>,
    terminals: TerminalPool<P>,
}

impl<P: DesktopPort> DevWorkspacePlugin<P> {
    pub fn new(workspace_root: PathBuf) -> Self {
        let registry = WorkspaceRegistryState::new(workspace_root, Vec::new(), Default::default());
        let mutations = Arc::new(tokio::sync::RwLock::new(()));
        let terminals = TerminalPool::new(registry.active_roots(), mutations.clone());
        Self {
            initial: Arc::new(registry.clone()),
            mutations,
            state: Arc::new(RwLock::new(registry)),
            terminals,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::build_manifest();
        manifest.runtime.parallel = false;
        manifest
    }
}

#[async_trait]
impl<P: DesktopPort> ZeroPrivilegePlugin for DevWorkspacePlugin<P> {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if !crate::workspace_sync::dynamic(host) {
            return Err(RuntimeError::PermissionDenied {
                plugin: DEV_WORKSPACE_PLUGIN_ID.into(),
                capability: format!("profile:{}:dev-workspace", host.runtime_profile()),
                reason: "agistack.dev-workspace is disabled outside desktop to protect host filesystem and PTY shells".into(),
            });
        }
        let terminals = self.terminals.clone();
        let workspace = crate::WorkspaceRoutes::new(
            Arc::clone(&self.state),
            Arc::clone(&self.mutations),
            move |roots| terminals.set_workspace_roots(roots),
        );
        let cold_start = (!self.terminals.published()).then(|| self.initial.as_ref().clone());
        workspace.activate_with_state(host, cold_start).await?;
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
                        let (limit, _) = match crate::adapter::query(&api, &req).await {
                            Ok(value) => value,
                            Err(error) => return error,
                        };
                        let roots = match scoped_roots::<P>(&s, &api, &req).await {
                            Ok(roots) => roots,
                            Err(resp) => return resp,
                        };
                        let labeled = workspace_folder_labels(&roots);
                        PluginHttpResponse::ok_json(&P::list_files(&labeled, query, limit))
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
                        let roots = match scoped_roots::<P>(&s, &api, &req).await {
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
        self.register_files(host)?;
        self.terminals.register(host)?;
        Ok(())
    }
}

/// The factory owns desktop resources across generations. Each activation
/// installs its own scoped handlers and holds no independent writer.
pub struct DevWorkspaceFactory<P: DesktopPort>(DevWorkspacePlugin<P>);

impl<P: DesktopPort> DevWorkspaceFactory<P> {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self(DevWorkspacePlugin::new(workspace_root))
    }
}

impl<P: DesktopPort> PluginFactory for DevWorkspaceFactory<P> {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::build_manifest()
    }
    fn manifest(&self) -> PluginManifestV2 {
        DevWorkspacePlugin::<P>::build_manifest()
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        if profile != "desktop" || !matches!(base_version, "0.2.2" | "0.2.3") {
            return None;
        }
        // The removed workspace settings page declared an empty object.
        let mut contract = self.guest_contract();
        contract.settings.schema = Some(json!({"type": "object", "properties": {}}));
        Some(contract)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.0.clone())
    }
}

async fn scoped_roots<P: DesktopPort>(
    state: &Arc<RwLock<WorkspaceRegistryState<P>>>,
    api: &ScopedHostApi,
    req: &agistack_plugin_sdk::native::PluginHttpRequest,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    if let Some(sid) = req.query_param("session_id") {
        let roots = state
            .read()
            .map_err(|_| PluginHttpResponse::error(503, "workspace unavailable"))?
            .active_roots();
        return crate::workspace_sync::session_roots::<P>(api, roots, &req.principal, sid, false)
            .await;
    }
    if let Some(selection) = req.query_param("selection") {
        return crate::routes::selection_roots::<P>(state, &req.principal, selection).await;
    }
    checked_roots(state)
}
