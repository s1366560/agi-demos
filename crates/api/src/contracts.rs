//! Strictly typed RPC and wire contracts exported directly to
//! `apps/web/src/generated/` via `ts-rs` (Rust equivalent of DSH Typert).
//!
//! Zero handwritten `Record<string, unknown>` protocol drift: every HTTP DTO
//! and WebSocket frame derives `TS` and is validated in CI.

use agistack_core::agent::projections::{
    AssistantStreamFrame, SessionProjectionsSnapshot, ToolCardProjection, ToolCardStatus,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, SessionEventEnvelope, TokenUsage, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::ToolCardView;
use agistack_core::model::{GraphEntity, Memory, Relationship};
use agistack_core::ports::ScheduledTriggerInfo;
use agistack_runtime::SettingsNamespaceSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct HealthResponse {
    pub status: String,
    pub profile: String,
    pub version: String,
    pub active_capabilities: Vec<String>,
    pub active_plugins: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AuthLoginRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AuthLoginResponse {
    pub token: String,
    pub user_id: String,
    pub email: String,
    pub tenant_id: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PresetSummaryDto {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub model: String,
    pub max_iterations: u32,
    pub can_spawn: bool,
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateSessionRequest {
    pub title: Option<String>,
    pub preset_id: Option<String>,
    #[serde(default)]
    pub workspace_root: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateSessionResponse {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionSummaryDto {
    pub session_id: String,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub agent_preset: Option<String>,
    pub workspace_root: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    #[ts(type = "number")]
    pub created_at_ms: u64,
    #[ts(type = "number")]
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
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
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SendMessageRequest {
    pub message: String,
    pub preset_id: Option<String>,
    #[serde(default)]
    pub attachment_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SendMessageResponse {
    pub session_id: String,
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: String,
    pub final_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SteerRequest {
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ForkSessionRequest {
    pub child_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TokenUsageDto {
    #[ts(type = "number")]
    pub prompt_tokens: u64,
    #[ts(type = "number")]
    pub completion_tokens: u64,
    #[ts(type = "number")]
    pub cached_tokens: u64,
    #[ts(type = "number")]
    pub cache_write_tokens: u64,
}

impl From<&TokenUsage> for TokenUsageDto {
    fn from(u: &TokenUsage) -> Self {
        Self {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            cached_tokens: u.cached_tokens,
            cache_write_tokens: u.cache_write_tokens,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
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

impl From<&ToolCardView> for ToolCardViewDto {
    fn from(v: &ToolCardView) -> Self {
        match v {
            ToolCardView::Generic { title, summary } => Self::Generic {
                title: title.clone(),
                summary: summary.clone(),
            },
            ToolCardView::Diff {
                title,
                path,
                added_lines,
                removed_lines,
            } => Self::Diff {
                title: title.clone(),
                path: path.clone(),
                added_lines: *added_lines,
                removed_lines: *removed_lines,
            },
            ToolCardView::Terminal {
                title,
                command,
                exit_code,
            } => Self::Terminal {
                title: title.clone(),
                command: command.clone(),
                exit_code: *exit_code,
            },
            ToolCardView::Search {
                title,
                query,
                hit_count,
            } => Self::Search {
                title: title.clone(),
                query: query.clone(),
                hit_count: *hit_count,
            },
            ToolCardView::McpApp { title, app_id } => Self::McpApp {
                title: title.clone(),
                app_id: app_id.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ToolCardDto {
    pub call_id: String,
    pub name: String,
    pub turn: u32,
    pub step: u32,
    pub status: String,
    pub is_error: bool,
    pub view: Option<ToolCardViewDto>,
}

impl From<&ToolCardProjection> for ToolCardDto {
    fn from(c: &ToolCardProjection) -> Self {
        let status = match c.status {
            ToolCardStatus::Running => "running",
            ToolCardStatus::Succeeded => "succeeded",
            ToolCardStatus::Failed => "failed",
        };
        Self {
            call_id: c.call_id.clone(),
            name: c.name.clone(),
            turn: c.turn,
            step: c.step,
            status: status.to_string(),
            is_error: c.is_error,
            view: c.view.as_ref().map(ToolCardViewDto::from),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TeamTaskDto {
    pub id: String,
    #[ts(type = "number")]
    pub revision: u64,
    pub subject: String,
    pub description: String,
    pub status: String,
    pub owner_id: Option<String>,
    pub owner_name: Option<String>,
    pub blocked_by: Vec<String>,
    pub write_scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionSnapshotDto {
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

impl From<&SessionProjectionsSnapshot> for SessionSnapshotDto {
    fn from(s: &SessionProjectionsSnapshot) -> Self {
        Self {
            session_id: s.session_id.clone(),
            event_count: s.event_count,
            active_surface_count: s.active_surface_count,
            current_turn: s.current_turn,
            total_usage: TokenUsageDto::from(&s.total_usage),
            tool_cards: s.tool_cards.iter().map(ToolCardDto::from).collect(),
            team_tasks: s
                .team_tasks
                .iter()
                .map(|t| TeamTaskDto {
                    id: t.id.clone(),
                    revision: t.revision,
                    subject: t.subject.clone(),
                    description: t.description.clone(),
                    status: format_team_task_status(t.status),
                    owner_id: t.owner_id.clone(),
                    owner_name: t.owner_name.clone(),
                    blocked_by: t.blocked_by.clone(),
                    write_scopes: t.write_scopes.clone(),
                })
                .collect(),
            pending_inbox_next_turn: s.pending_inbox_next_turn,
            pending_inbox_next_step: s.pending_inbox_next_step,
            pending_hitl_calls: s.pending_hitl_calls.clone(),
            last_turn_end_reason: s.last_turn_end_reason.map(format_turn_end_reason),
        }
    }
}

fn format_team_task_status(s: agistack_core::agent::session::TeamTaskStatus) -> String {
    use agistack_core::agent::session::TeamTaskStatus;
    match s {
        TeamTaskStatus::Pending => "pending",
        TeamTaskStatus::InProgress => "in_progress",
        TeamTaskStatus::Completed => "completed",
        TeamTaskStatus::Deleted => "deleted",
    }
    .to_string()
}

pub fn format_turn_end_reason(r: TurnEndReason) -> String {
    match r {
        TurnEndReason::Completed => "completed",
        TurnEndReason::Aborted => "aborted",
        TurnEndReason::Error => "error",
        TurnEndReason::MaxSteps => "max_steps",
        TurnEndReason::Refusal => "refusal",
        TurnEndReason::AwaitingHuman => "awaiting_human",
    }
    .to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum StreamFrameDto {
    Start {
        turn: u32,
        step: u32,
    },
    TextDelta {
        turn: u32,
        step: u32,
        text: String,
    },
    ThinkingDelta {
        turn: u32,
        step: u32,
        text: String,
    },
    ToolCallDelta {
        turn: u32,
        step: u32,
        call_id: String,
        #[serde(default)]
        #[ts(optional)]
        name: Option<String>,
        delta: String,
    },
    End {
        turn: u32,
        step: u32,
        interrupted: bool,
    },
}

impl From<&AssistantStreamFrame> for StreamFrameDto {
    fn from(f: &AssistantStreamFrame) -> Self {
        match f {
            AssistantStreamFrame::Start { turn, step } => Self::Start {
                turn: *turn,
                step: *step,
            },
            AssistantStreamFrame::Chunk { turn, step, delta } => match delta {
                CompactStreamFrame::TextDelta { text } => Self::TextDelta {
                    turn: *turn,
                    step: *step,
                    text: text.clone(),
                },
                CompactStreamFrame::ThinkingDelta { text } => Self::ThinkingDelta {
                    turn: *turn,
                    step: *step,
                    text: text.clone(),
                },
                CompactStreamFrame::ToolCallDelta {
                    call_id,
                    name,
                    delta,
                } => Self::ToolCallDelta {
                    turn: *turn,
                    step: *step,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    delta: delta.clone(),
                },
            },
            AssistantStreamFrame::End {
                turn,
                step,
                interrupted,
            } => Self::End {
                turn: *turn,
                step: *step,
                interrupted: *interrupted,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionEventDto {
    #[ts(type = "number")]
    pub seq: u64,
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    pub event_type: String,
    pub text: Option<String>,
    #[ts(type = "Record<string, unknown>")]
    pub payload: Value,
}

impl From<&SessionEventEnvelope> for SessionEventDto {
    fn from(ev: &SessionEventEnvelope) -> Self {
        let payload = serde_json::to_value(&ev.payload).unwrap_or(Value::Null);
        let event_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let text = extract_event_text(ev);
        Self {
            seq: ev.seq,
            timestamp_ms: ev.timestamp_ms,
            event_type,
            text,
            payload,
        }
    }
}

fn extract_event_text(ev: &SessionEventEnvelope) -> Option<String> {
    use agistack_core::agent::session::SessionEventPayload;
    let blocks = match &ev.payload {
        SessionEventPayload::UserMessage { content, .. }
        | SessionEventPayload::AssistantMessage { content, .. }
        | SessionEventPayload::SystemMessage { content, .. }
        | SessionEventPayload::ToolResult { content, .. } => content,
        _ => return None,
    };
    let joined = blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => format!("[spill:{spill_id}] {preview}"),
            ContentBlock::ImageRef { media_id, .. } => format!("[image:{media_id}]"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.is_empty()).then_some(joined)
}

/// The 3 canonical WebSocket server-to-client wire frames.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "wire", rename_all = "snake_case")]
pub enum ServerWireFrame {
    SessionEvent {
        session_id: String,
        event: SessionEventDto,
    },
    StreamFrame {
        session_id: String,
        frame: StreamFrameDto,
    },
    Projection {
        session_id: String,
        snapshot: SessionSnapshotDto,
    },
    Error {
        message: String,
    },
}

/// Canonical WebSocket client-to-server commands.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientWireCommand {
    Subscribe {
        session_id: String,
    },
    SendMessage {
        session_id: String,
        message: String,
        preset_id: Option<String>,
        #[serde(default)]
        attachment_ids: Vec<String>,
    },
    Steer {
        session_id: String,
        message: String,
    },
    Cancel {
        session_id: String,
    },
    ResolveApproval {
        session_id: String,
        call_id: String,
        decision: String,
        text: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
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
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ResolveApprovalRequest {
    /// `"approve_once" | "approve_session" | "deny" | "answer"`
    pub decision: String,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PermissionPresetDto {
    pub preset: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MintApiKeyRequest {
    pub label: String,
    #[serde(default)]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MintApiKeyResponse {
    pub key_id: String,
    pub prefix: String,
    pub plaintext_key: String,
    pub label: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MemoryItemDto {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<Memory> for MemoryItemDto {
    fn from(m: Memory) -> Self {
        Self {
            id: m.id,
            project_id: m.project_id,
            title: m.title,
            content: m.content,
            tags: m.tags,
            created_at_ms: m.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateMemoryRequest {
    pub project_id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphNodeDto {
    pub uuid: String,
    pub name: String,
    pub entity_type: String,
    pub summary: String,
}

impl From<GraphEntity> for GraphNodeDto {
    fn from(e: GraphEntity) -> Self {
        Self {
            uuid: e.uuid,
            name: e.name,
            entity_type: e.entity_type,
            summary: e.summary,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphEdgeDto {
    pub uuid: String,
    pub source_uuid: String,
    pub target_uuid: String,
    pub relation_type: String,
    pub fact: String,
}

impl From<Relationship> for GraphEdgeDto {
    fn from(r: Relationship) -> Self {
        Self {
            uuid: r.uuid,
            source_uuid: r.source_uuid,
            target_uuid: r.target_uuid,
            relation_type: r.relation_type,
            fact: r.fact,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphSliceDto {
    pub project_id: String,
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ScheduleDto {
    pub id: String,
    pub title: String,
    pub kind: String,
    #[ts(type = "number | null")]
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
}

impl From<ScheduledTriggerInfo> for ScheduleDto {
    fn from(s: ScheduledTriggerInfo) -> Self {
        Self {
            id: s.id,
            title: s.title,
            kind: s.kind,
            next_fire_at_ms: s.next_fire_at_ms,
            active: s.active,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SettingsNamespaceDto {
    pub namespace: String,
    pub title: String,
    pub description: String,
    #[ts(type = "Record<string, unknown>")]
    pub json_schema: Value,
    #[ts(type = "Record<string, unknown>")]
    pub current_value: Value,
}

impl SettingsNamespaceDto {
    pub fn from_spec(spec: SettingsNamespaceSpec, current_value: Value) -> Self {
        Self {
            namespace: spec.namespace,
            title: spec.title,
            description: spec.description,
            json_schema: spec.json_schema,
            current_value,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct McpServerSummaryDto {
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    #[ts(type = "number")]
    pub call_timeout_ms: u64,
    pub tool_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AddMcpServerRequest {
    pub name: String,
    /// `"stdio" | "http" | "ws"`
    pub transport: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub call_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DirectoryEntryDto {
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
    pub primary_root: String,
    pub name: String,
    #[serde(default)]
    pub folders: Vec<WorkspaceFolderDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceInfoDto {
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
    pub path: String,
    #[serde(default)]
    #[ts(optional)]
    pub folders: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SwitchWorkspaceResponse {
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
