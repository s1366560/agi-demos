//! Public contracts for agistack.dev-workspace.
#[cfg(feature = "in-host")]
mod access;
mod desktop;
mod folders;
#[cfg(feature = "in-host")]
pub use access::{WorkspaceAccess, WorkspaceUpdate};
pub use desktop::{
    CreateDirectoryRequest, CreateTerminalRequest, CreateWorktreeRequest, DirectoryEntryDto,
    DirectoryListResponse, FileContentResponse, GitOptionsDto, TerminalSessionDto,
    WorkspaceFileEntryDto, WorkspaceMetadataDto, WorktreeDto, WorktreeMode,
};

pub use folders::{
    AddWorkspaceFolderRequest, SwitchWorkspaceRequest, SwitchWorkspaceResponse,
    UpdateWorkspaceFoldersRequest, WorkspaceFolderDto, WorkspaceInfoDto, WorkspaceProfileDto,
    WorkspaceReloadNotificationDto, WorkspaceReloadResponse,
};
use serde::{Deserialize, Serialize};

pub const DEV_WORKSPACE_PLUGIN_ID: &str = "agistack.dev-workspace";
pub const TOPIC_WORKSPACE_SWITCHED: &str = "workspace.switched";
pub const TOPIC_WORKSPACE_RELOAD: &str = "workspace.reload";
pub const TOPIC_WORKSPACE_SNAPSHOT: &str = "workspace.snapshot";
pub const TOPIC_WORKSPACE_CHANGES: &str = "workspace.changes";
pub const TOPIC_WORKSPACE_REVERT: &str = "workspace.revert";

/// Supplied by the active workspace authority. Notifications only invalidate it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub workspace_id: String,
    pub revision: u32,
    pub root: String,
    pub roots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub snapshot: WorkspaceSnapshot,
    pub file: Option<RevertFileRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewResponse {
    Changes(Vec<WorkspaceChangeDto>),
    Reverted { path: String, reverted: bool },
    Conflict,
    InvalidPath,
    Forbidden,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceChangeDto {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    // Opaque digest of the reviewed file, workspace binding and Git state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub file_version: Option<String>,
    pub path: String,
    pub status: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder_name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct RevertFileRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    // Opaque digest of the reviewed file, workspace binding and Git state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub file_version: Option<String>,
    pub path: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder_root: Option<String>,
}
