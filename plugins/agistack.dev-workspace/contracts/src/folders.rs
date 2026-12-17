//! Multi-folder registry requests, snapshots and reload notifications.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceFolderDto {
    pub path: String,
    pub name: String,
    pub is_primary: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub git_branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceProfileDto {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workspace_id: Option<String>,
    pub primary_root: String,
    pub name: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
}

/// Snapshot returned by GET /workspace and successful workspace mutations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceInfoDto {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workspace_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    pub current_root: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
    #[serde(default)]
    pub recent_workspaces: Vec<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceProfileDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SwitchWorkspaceRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    pub path: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folders: Option<Vec<String>>,
}

/// Legacy client view assembled from WorkspaceInfoDto and subsystem status.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SwitchWorkspaceResponse {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workspace_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    pub current_root: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
    #[serde(default)]
    pub recent_workspaces: Vec<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceProfileDto>,
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct AddWorkspaceFolderRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    pub path: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workspace_root: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub make_primary: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct UpdateWorkspaceFoldersRequest {
    // Omit to keep the profile name. An empty name restores the folder label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<u32>,
    pub folders: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub workspace_root: Option<String>,
}

/// Legacy aggregate counts retained for existing clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceReloadResponse {
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
}

/// The POST /workspace/reload response counts notified subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkspaceReloadNotificationDto {
    pub root: String,
    pub roots: Vec<String>,
    pub notified: usize,
}
