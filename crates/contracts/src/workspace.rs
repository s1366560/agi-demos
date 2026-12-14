//! Workspace, filesystem browser, git diff/worktree, and PTY terminal DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DirectoryEntryDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub folder_root: Option<String>,
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_hidden: bool,
    #[ts(type = "number")]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceMetadataDto {
    pub git_branch: Option<String>,
    pub skills_count: usize,
    pub rules_count: usize,
    pub detected_languages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DirectoryListResponse {
    pub path: String,
    pub parent_path: Option<String>,
    pub home_path: Option<String>,
    pub entries: Vec<DirectoryEntryDto>,
    pub metadata: WorkspaceMetadataDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateDirectoryRequest {
    // Desktop picker only, for a new workspace outside existing mounts.
    #[serde(default)]
    #[ts(optional)]
    pub picker: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
    pub parent: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceFolderDto {
    pub path: String,
    pub name: String,
    pub is_primary: bool,
    #[serde(default)]
    #[ts(optional)]
    pub git_branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceProfileDto {
    #[serde(default)]
    #[ts(optional)]
    pub workspace_id: Option<String>,
    pub primary_root: String,
    pub name: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceInfoDto {
    #[serde(default)]
    #[ts(optional)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub current_root: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
    #[serde(default)]
    pub recent_workspaces: Vec<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceProfileDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SwitchWorkspaceRequest {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub path: String,
    #[serde(default)]
    #[ts(optional)]
    pub folders: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SwitchWorkspaceResponse {
    #[serde(default)]
    #[ts(optional)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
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

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AddWorkspaceFolderRequest {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub path: String,
    #[serde(default)]
    #[ts(optional)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub make_primary: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct UpdateWorkspaceFoldersRequest {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub folders: Vec<String>,
    #[serde(default)]
    #[ts(optional)]
    pub workspace_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceFileEntryDto {
    pub path: String,
    pub is_dir: bool,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[serde(default)]
    #[ts(optional)]
    pub folder_name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceChangeDto {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub path: String,
    pub status: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff: String,
    #[serde(default)]
    #[ts(optional)]
    pub folder_name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RevertFileRequest {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    pub path: String,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct FileContentResponse {
    pub path: String,
    pub language: String,
    pub content: String,
    pub line_count: usize,
    #[ts(type = "number")]
    pub size_bytes: u64,
    pub truncated: bool,
    pub is_binary: bool,
    #[serde(default)]
    #[ts(optional)]
    pub folder_name: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceReloadResponse {
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorktreeDto {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
    pub bare: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateWorktreeRequest {
    #[serde(default)]
    #[ts(optional)]
    pub revision: Option<u32>,
    #[serde(default)]
    #[ts(optional)]
    pub folder_root: Option<String>,
    pub branch: String,
    #[serde(default, alias = "path")]
    pub dir_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TerminalSessionDto {
    pub terminal_id: String,
    pub cwd: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    pub alive: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateTerminalRequest {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}
