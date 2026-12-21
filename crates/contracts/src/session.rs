//! Session, approval, lineage, search, attachment, and projection snapshot DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

fn default_attachment_filename() -> String {
    "attachment.bin".to_string()
}

fn default_attachment_mime() -> String {
    "application/octet-stream".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PresetSummaryDto {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub model: String,
    pub max_iterations: u32,
    pub can_spawn: bool,
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionWorkspaceFolderDto {
    pub source_root: String,
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
}

/// A validated, ordered set of execution directories, primary first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionWorkspaceBindingDto {
    pub workspace_id: String,
    pub revision: u32,
    pub folders: Vec<SessionWorkspaceFolderDto>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CreateSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workspace_binding: Option<SessionWorkspaceBindingDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CreateSessionResponse {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionSummaryDto {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub format_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub inherited_event_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_preset_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub workspace_binding: Option<SessionWorkspaceBindingDto>,
    pub pinned: bool,
    pub archived: bool,
    #[ts(type = "number")]
    pub created_at_ms: u64,
    #[ts(type = "number")]
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct RenameSessionRequest {
    pub title: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UpdateSessionMetaRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SendMessageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub operation_id: Option<String>,
    pub message: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub attachment_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SendMessageResponse {
    pub session_id: String,
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: String,
    pub final_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SteerRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_turn: Option<u32>,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ForkSessionRequest {
    #[serde(default)]
    pub child_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub at_seq: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TokenUsageDto {
    #[ts(type = "number")]
    pub prompt_tokens: u64,
    #[ts(type = "number")]
    pub completion_tokens: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub cached_tokens: u64,
    #[serde(default)]
    #[ts(type = "number")]
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "card", rename_all = "snake_case")]
pub enum ToolCardViewDto {
    Generic {
        title: String,
        summary: Option<String>,
    },
    Diff {
        title: String,
        path: String,
        added_lines: usize,
        removed_lines: usize,
    },
    Terminal {
        title: String,
        command: String,
        exit_code: Option<i32>,
    },
    Search {
        title: String,
        query: String,
        hit_count: usize,
    },
    McpApp {
        title: String,
        app_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ToolCardDto {
    pub call_id: String,
    pub name: String,
    pub turn: u32,
    pub step: u32,
    pub status: String,
    pub is_error: bool,
    pub view: Option<ToolCardViewDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct TeamTaskDto {
    pub id: String,
    #[ts(type = "number")]
    pub revision: u64,
    pub subject: String,
    pub description: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub write_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionSnapshotDto {
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub plugin_projections: std::collections::BTreeMap<String, serde_json::Value>,
    pub session_id: String,
    pub event_count: usize,
    pub active_surface_count: usize,
    pub current_turn: u32,
    pub total_usage: TokenUsageDto,
    pub tool_cards: Vec<ToolCardDto>,
    pub team_tasks: Vec<TeamTaskDto>,
    pub pending_inbox_next_turn: usize,
    pub pending_inbox_next_step: usize,
    pub pending_hitl_calls: Vec<String>,
    pub last_turn_end_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PendingApprovalDto {
    pub call_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub kind: String,
    pub reason: String,
    pub raw_arguments: String,
    pub options: Vec<String>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ResolveApprovalRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub expected_turn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub expected_approval_ms: Option<i64>,
    // `"approve_once" | "approve_session" | "deny" | "answer"`
    pub decision: String,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct PermissionPresetDto {
    pub preset: String,
    // Reported by GET only. Writes always authorize the authenticated principal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub can_change: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionSearchHitDto {
    pub session_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionLineageDto {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    #[ts(type = "number")]
    pub inherited_event_count: u64,
    pub ancestors: Vec<String>,
    pub children: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct AttachmentMetaDto {
    pub id: String,
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    #[ts(type = "number")]
    pub byte_size: u64,
    pub sha256: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UploadAttachmentRequest {
    #[serde(default)]
    pub session_id: String,
    #[serde(default = "default_attachment_filename")]
    pub filename: String,
    #[serde(default = "default_attachment_mime")]
    pub mime_type: String,
    #[serde(default)]
    pub data_base64: String,
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    #[test]
    fn old_requests_remain_dynamic_and_fixed_requests_preserve_order() {
        let old: CreateSessionRequest = serde_json::from_str("{}").unwrap();
        assert!(old.workspace_binding.is_none());
        let request: CreateSessionRequest = serde_json::from_value(serde_json::json!({
            "workspace_binding":{"workspace_id":"a","revision":8,"folders":[
                {"source_root":"/repo","path":"/wt","branch":"feat/ui","head":"0123456"},
                {"source_root":"/docs","path":"/docs"}]}
        }))
        .unwrap();
        let binding = request.workspace_binding.unwrap();
        assert_eq!(binding.folders[0].path, "/wt");
        assert_eq!(binding.folders[1].branch, None);
    }
}
