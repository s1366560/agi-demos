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
pub struct DesktopTerminals(TerminalManager);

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
