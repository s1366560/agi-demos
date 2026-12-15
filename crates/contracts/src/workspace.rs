//! Workspace, filesystem browser, git diff/worktree, and PTY terminal DTOs.

pub use agistack_dev_workspace_contracts::{
    AddWorkspaceFolderRequest, RevertFileRequest, SwitchWorkspaceRequest, SwitchWorkspaceResponse,
    UpdateWorkspaceFoldersRequest, WorkspaceChangeDto, WorkspaceFolderDto, WorkspaceInfoDto,
    WorkspaceProfileDto, WorkspaceReloadResponse,
};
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

#[cfg(test)]
mod tests {
    use agistack_dev_workspace_contracts as plugin;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn legacy_multi_folder_requests_keep_defaults_and_revision() {
        let switch: plugin::SwitchWorkspaceRequest =
            from_value::<crate::SwitchWorkspaceRequest>(json!({"path":"/a"})).unwrap();
        assert_eq!(switch.folders, None);
        assert_eq!(switch.revision, None);
        let add: plugin::AddWorkspaceFolderRequest =
            from_value::<crate::AddWorkspaceFolderRequest>(json!({"path":"/b"})).unwrap();
        assert_eq!(add.workspace_root, None);
        assert_eq!(add.make_primary, None);
        let request = json!({"folders":["/b","/a"],"workspace_root":"/a","revision":7});
        let update: crate::UpdateWorkspaceFoldersRequest =
            from_value::<plugin::UpdateWorkspaceFoldersRequest>(request.clone()).unwrap();
        assert_eq!(to_value(update).unwrap(), request);
    }

    #[test]
    fn workspace_switch_returns_the_snapshot_consumed_by_legacy_clients() {
        let folder = json!({"path":"/a","name":"a","is_primary":true,"git_branch":null});
        let response = json!({
            "workspace_id":"w", "revision":8, "current_root":"/a",
            "folders":[folder], "recent_workspaces":["/a"],
            "workspaces":[{"workspace_id":"w","primary_root":"/a","name":"a","folders":[folder]}]
        });
        let state: crate::WorkspaceInfoDto =
            from_value::<plugin::WorkspaceInfoDto>(response.clone()).unwrap();
        let _: &crate::WorkspaceFolderDto = &state.folders[0];
        let _: &crate::WorkspaceProfileDto = &state.workspaces[0];
        assert_eq!(to_value(state).unwrap(), response);
        let prior: plugin::WorkspaceInfoDto =
            from_value::<crate::WorkspaceInfoDto>(json!({"current_root":"/legacy"})).unwrap();
        assert!(prior.folders.is_empty() && prior.workspaces.is_empty());
        assert_eq!(prior.workspace_id, None);
        assert_eq!(prior.revision, None);
    }

    #[test]
    fn client_switch_response_keeps_the_optional_language_and_subsystem_counts() {
        let response = json!({
            "workspace_id":null, "revision":null, "current_root":"/a", "folders":[],
            "recent_workspaces":[], "workspaces":[], "skills_count":1,
            "workflows_count":2, "rules_count":3, "lsp_active":false, "lsp_language":null
        });
        let legacy: crate::SwitchWorkspaceResponse =
            from_value::<plugin::SwitchWorkspaceResponse>(response.clone()).unwrap();
        assert_eq!(to_value(legacy).unwrap(), response);
    }

    #[test]
    fn workspace_reload_returns_a_receipt_and_retains_the_legacy_counts_type() {
        let receipt = plugin::WorkspaceReloadNotificationDto {
            root: "/a".into(),
            roots: vec!["/a".into(), "/b".into()],
            notified: 2,
        };
        assert_eq!(
            to_value(receipt).unwrap(),
            json!({"root":"/a","roots":["/a","/b"],"notified":2})
        );
        let counts: crate::WorkspaceReloadResponse = plugin::WorkspaceReloadResponse {
            skills_count: 1,
            workflows_count: 2,
            rules_count: 3,
        };
        assert_eq!(
            to_value(counts).unwrap(),
            json!({"skills_count":1,"workflows_count":2,"rules_count":3})
        );
    }
}
