//! Bind the desktop workspace to its host-owned PTYs, file index and Git service.
use super::dev_workspace_registry::DesktopFolders;
use agistack_core::ports::CoreResult;
use agistack_dev_workspace::{DesktopPort, TerminalPort};
use agistack_dev_workspace_contracts::{
    CreateWorktreeRequest, GitOptionsDto, TerminalSessionDto, WorkspaceFileEntryDto, WorktreeDto,
};
use agistack_harness::{
    list_workspace_files_multi, worktree::WorktreeError, TerminalManager, TerminalSessionInfo,
    WorktreeService,
};
use std::path::PathBuf;
use tokio::sync::broadcast;

#[cfg(test)]
pub use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;
pub(super) type DevWorkspaceFactory = agistack_dev_workspace::DevWorkspaceFactory<DesktopFolders>;
#[cfg(test)]
pub(super) type DevWorkspacePlugin = agistack_dev_workspace::DevWorkspacePlugin<DesktopFolders>;

impl DesktopPort for DesktopFolders {
    type Terminal = DesktopTerminals;
    fn terminals(primary: PathBuf) -> Self::Terminal {
        DesktopTerminals(TerminalManager::new(primary))
    }
    fn list_files(
        roots: &[(String, PathBuf)],
        query: &str,
        limit: usize,
    ) -> Vec<WorkspaceFileEntryDto> {
        list_workspace_files_multi(roots, query, limit)
            .into_iter()
            .map(|file| WorkspaceFileEntryDto {
                path: file.path,
                is_dir: file.is_dir,
                size_bytes: file.size_bytes,
                folder_name: file.folder_name,
                folder_root: file.folder_root,
            })
            .collect()
    }
    fn list_worktrees(root: PathBuf) -> CoreResult<Vec<WorktreeDto>> {
        WorktreeService::from_mount(root).list()
    }
    fn git_options(root: PathBuf) -> Result<GitOptionsDto, (u16, String)> {
        WorktreeService::from_mount(root)
            .options()
            .map_err(worktree_error)
    }
    fn create_worktree(
        root: PathBuf,
        request: CreateWorktreeRequest,
    ) -> Result<WorktreeDto, (u16, String)> {
        WorktreeService::from_mount(root)
            .prepare(
                request.mode.unwrap_or_default(),
                &request.branch,
                request.base_ref.as_deref(),
                &request.dir_name,
            )
            .map_err(worktree_error)
    }
    fn remove_worktree(root: PathBuf, path: &str) -> CoreResult<()> {
        WorktreeService::from_mount(root).remove(path)
    }
}

fn worktree_error(error: WorktreeError) -> (u16, String) {
    match error {
        WorktreeError::Invalid(msg) => (400, msg),
        WorktreeError::Forbidden(msg) => (403, msg),
        WorktreeError::Conflict(msg) => (409, msg),
        WorktreeError::Unavailable(msg) => (503, msg),
    }
}

#[derive(Clone)]
pub(super) struct DesktopTerminals(TerminalManager);

fn terminal(info: TerminalSessionInfo) -> TerminalSessionDto {
    TerminalSessionDto {
        terminal_id: info.terminal_id,
        session_id: None,
        cwd: info.cwd,
        shell: info.shell,
        cols: info.cols,
        rows: info.rows,
        created_at_ms: info.created_at_ms,
        alive: info.alive,
    }
}

impl TerminalPort for DesktopTerminals {
    fn set_workspace_roots(&self, roots: Vec<PathBuf>) {
        self.0.set_workspace_roots(roots);
    }
    fn workspace_roots(&self) -> Vec<PathBuf> {
        self.0.workspace_roots()
    }
    fn list(&self) -> Vec<TerminalSessionDto> {
        self.0.list().into_iter().map(terminal).collect()
    }
    fn spawn(&self, cwd: &str, cols: u16, rows: u16) -> CoreResult<TerminalSessionDto> {
        self.0.spawn(Some(cwd), cols, rows).map(terminal)
    }
    fn close(&self, id: &str) -> bool {
        self.0.close(id)
    }
    fn subscribe(&self, id: &str) -> Option<(Vec<u8>, broadcast::Receiver<Vec<u8>>)> {
        self.0.subscribe(id)
    }
    fn write_input(&self, id: &str, data: &[u8]) -> CoreResult<()> {
        self.0.write_input(id, data)
    }
    fn resize(&self, id: &str, cols: u16, rows: u16) -> CoreResult<()> {
        self.0.resize(id, cols, rows)
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use agistack_plugins::PluginManager;
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::{
        ws_channel_pair, HostKernel, PluginHttpRequest, PluginWsSession, PrincipalContext,
        ScopedWsPort, WsFrame, WsStream,
    };
    use serde_json::{json, Value};
    use std::sync::Arc;

    async fn request(
        kernel: &HostKernel,
        method: &str,
        path: &str,
        principal: &PrincipalContext,
    ) -> (u16, Value) {
        let route = kernel
            .routes()
            .match_route(DEV_WORKSPACE_PLUGIN_ID, method, path)
            .unwrap();
        let response = (route.handler)(PluginHttpRequest {
            method: method.to_owned(),
            plugin_id: DEV_WORKSPACE_PLUGIN_ID.to_owned(),
            relative_path: path.to_owned(),
            full_path: route.info.full_path,
            path_params: route.path_params,
            query: Default::default(),
            headers: Default::default(),
            body: Vec::new(),
            principal: principal.clone(),
            trace_id: "pty-test".into(),
        })
        .await;
        (
            response.status,
            serde_json::from_slice(response.body_bytes()).unwrap(),
        )
    }

    #[tokio::test]
    async fn standalone_terminals_are_scoped_by_tenant_and_user() {
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let pm = PluginManager::new(
            "desktop",
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let mounted = dir.path().join("mounted");
        std::fs::create_dir(&mounted).unwrap();
        pm.register_native_plugin(Arc::new(DevWorkspaceFactory::new(mounted.clone())));
        pm.bootstrap_all(&[DEV_WORKSPACE_PLUGIN_ID.to_owned()])
            .await;
        let owner = PrincipalContext::local_desktop();
        let (status, created) = request(&kernel, "POST", "/terminals", &owner).await;
        assert_eq!(status, 200);
        assert_eq!(created["session_id"], Value::Null);
        let id = created["terminal_id"].as_str().unwrap();
        let path = format!("/terminals/{id}");
        for other in [
            PrincipalContext {
                tenant_id: "another".into(),
                ..owner.clone()
            },
            PrincipalContext {
                user_id: "another".into(),
                ..owner.clone()
            },
        ] {
            assert_eq!(
                request(&kernel, "GET", "/terminals", &other).await,
                (200, json!([]))
            );
            assert_eq!(request(&kernel, "DELETE", &path, &other).await.0, 404);
            let route = kernel
                .ws_routes()
                .match_ws(DEV_WORKSPACE_PLUGIN_ID, &path)
                .unwrap();
            let ((_tx, mut output), (sink, stream)) = ws_channel_pair(4);
            let ws = PluginWsSession {
                plugin_id: DEV_WORKSPACE_PLUGIN_ID.to_owned(),
                relative_path: path.clone(),
                path_params: route.path_params,
                query: Default::default(),
                principal: other,
                stream: Box::new(stream),
                sink: Box::new(sink),
            };
            tokio::time::timeout(std::time::Duration::from_secs(2), (route.handler)(ws))
                .await
                .unwrap();
            assert_eq!(output.next_frame().await, Some(WsFrame::Close));
        }
        assert_eq!(
            request(&kernel, "GET", "/terminals", &owner).await.1[0]["terminal_id"],
            id
        );
        assert_eq!(request(&kernel, "DELETE", &path, &owner).await.0, 200);
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let original = dir.path().join("original");
            std::fs::rename(&mounted, original).unwrap();
            std::os::unix::fs::symlink(outside.path(), &mounted).unwrap();
            assert_eq!(request(&kernel, "POST", "/terminals", &owner).await.0, 403);
        }
        kernel.dispose().await;
    }
}

#[cfg(test)]
#[path = "dev_workspace_git_tests.rs"]
mod git_tests;
