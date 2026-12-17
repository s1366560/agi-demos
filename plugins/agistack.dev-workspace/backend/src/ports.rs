//! Native services exposed to this desktop workspace. Each PTY group belongs
//! to one activation and follows only that activation's mounted directories.
use crate::WorkspaceFolderPort;
use agistack_core::ports::CoreResult;
use agistack_dev_workspace_contracts::{
    CreateWorktreeRequest, GitOptionsDto, TerminalSessionDto, WorkspaceFileEntryDto, WorktreeDto,
};
use std::path::PathBuf;
use tokio::sync::broadcast;

pub trait DesktopPort: WorkspaceFolderPort {
    type Terminal: TerminalPort;
    fn terminals(primary: PathBuf) -> Self::Terminal;
    fn list_files(
        roots: &[(String, PathBuf)],
        query: &str,
        limit: usize,
    ) -> Vec<WorkspaceFileEntryDto>;
    fn list_worktrees(root: PathBuf) -> CoreResult<Vec<WorktreeDto>>;
    fn git_options(root: PathBuf) -> Result<GitOptionsDto, (u16, String)>;
    fn create_worktree(
        root: PathBuf,
        request: CreateWorktreeRequest,
    ) -> Result<WorktreeDto, (u16, String)>;
    fn remove_worktree(root: PathBuf, path: &str) -> CoreResult<()>;
}

pub trait TerminalPort: Clone + Send + Sync + 'static {
    fn set_workspace_roots(&self, roots: Vec<PathBuf>);
    fn workspace_roots(&self) -> Vec<PathBuf>;
    fn list(&self) -> Vec<TerminalSessionDto>;
    fn spawn(&self, cwd: &str, cols: u16, rows: u16) -> CoreResult<TerminalSessionDto>;
    fn close(&self, id: &str) -> bool;
    fn subscribe(&self, id: &str) -> Option<(Vec<u8>, broadcast::Receiver<Vec<u8>>)>;
    fn write_input(&self, id: &str, data: &[u8]) -> CoreResult<()>;
    fn resize(&self, id: &str, cols: u16, rows: u16) -> CoreResult<()>;
}
