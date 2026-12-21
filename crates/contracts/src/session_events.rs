//! Discriminated `SessionEventDto` and `SessionEventPayloadDto` wire contracts
//! mirroring `agistack_core::SessionEventPayload` without coupling to `agistack-core`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::session::{TeamTaskDto, TokenUsageDto};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct LlmNetworkErrorDto {
    pub code: String,
    pub provider: String,
    pub diagnostic_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentBlockDto {
    Text {
        text: String,
    },
    ImageRef {
        media_id: String,
        mime_type: String,
        #[serde(default)]
        offloaded: bool,
    },
    SpillPreview {
        spill_id: String,
        preview: String,
        total_lines: usize,
        total_bytes: usize,
    },
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        signature: Option<String>,
        #[serde(default)]
        redacted: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSourceDto {
    User,
    Injected {
        producer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        form: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "Record<string, unknown> | null")]
        metadata: Option<Value>,
    },
    CompactionCheckpoint {
        compaction_id: String,
    },
    AgentMessage {
        sender_session_id: String,
    },
    SubagentSettled {
        sender_session_id: String,
        summary: String,
        stop_reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactStreamFrameDto {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallDelta {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        name: Option<String>,
        delta: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ToolCallSpecDto {
    pub call_id: String,
    pub name: String,
    pub raw_arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ToolErrorInfoDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub effect: Option<crate::recovery::EffectStatus>,
    pub name: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct EpochHeaderDto {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct QueuedInputDto {
    pub message_id: String,
    pub content: Vec<ContentBlockDto>,
    pub source: MessageSourceDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SubagentCatalogEntryDto {
    pub child_session_id: String,
    pub parent_session_id: String,
    pub name: String,
    pub mode: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SessionEventPayloadDto {
    TurnStart {
        turn: u32,
    },
    TurnEnd {
        turn: u32,
        #[ts(
            type = "\"completed\" | \"aborted\" | \"error\" | \"max_steps\" | \"refusal\" | \"awaiting_human\""
        )]
        reason: String,
    },
    StepStart {
        turn: u32,
        step: u32,
    },
    StepEnd {
        turn: u32,
        step: u32,
    },
    RequestHeader {
        header: EpochHeaderDto,
        #[ts(type = "\"initial\" | \"resume\" | \"change\" | \"series\"")]
        reason: String,
        #[serde(default)]
        starts_series: bool,
    },
    RequestContext {
        provider: String,
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number | null")]
        context_window: Option<u64>,
    },
    SystemMessage {
        turn: u32,
        step: u32,
        content: Vec<ContentBlockDto>,
        source_id: String,
        #[serde(default)]
        reset: bool,
    },
    UserMessage {
        message_id: String,
        content: Vec<ContentBlockDto>,
        source: MessageSourceDto,
    },
    AssistantMessage {
        turn: u32,
        step: u32,
        content: Vec<ContentBlockDto>,
        #[serde(default)]
        tool_calls: Vec<ToolCallSpecDto>,
        #[serde(default)]
        stream: Vec<CompactStreamFrameDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        usage: Option<TokenUsageDto>,
        #[serde(default)]
        interrupted: bool,
    },
    AssistantAttempt {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        failure: Option<crate::recovery::FailureInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        network_error: Option<LlmNetworkErrorDto>,
        turn: u32,
        step: u32,
        stream: Vec<CompactStreamFrameDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        usage: Option<TokenUsageDto>,
    },
    ToolCall {
        turn: u32,
        step: u32,
        call_id: String,
        name: String,
        raw_arguments: String,
    },
    ToolResult {
        turn: u32,
        step: u32,
        call_id: String,
        is_error: bool,
        content: Vec<ContentBlockDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<ToolErrorInfoDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "Record<string, unknown> | null")]
        meta: Option<Value>,
    },
    ToolPtcDispatch {
        parent_call_id: String,
        sub_call_id: String,
        name: String,
        is_error: bool,
        content: Vec<ContentBlockDto>,
    },
    InboxSpliced {
        #[ts(type = "\"next_turn\" | \"next_step\"")]
        target: String,
        start: usize,
        delete_count: usize,
        inserted: Vec<QueuedInputDto>,
    },
    CompactionStart {
        compaction_id: String,
        turn: Option<u32>,
    },
    CompactionSummary {
        compaction_id: String,
        #[ts(type = "[number, number]")]
        shadowed_range: (u64, u64),
        #[ts(type = "Array<number>")]
        shadowed_seqs: Vec<u64>,
        #[ts(type = "number")]
        shadowed_tokens: u64,
        provider: String,
        model: String,
    },
    CompactionEnd {
        compaction_id: String,
        turn: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<String>,
    },
    ImageOffload {
        #[ts(type = "number")]
        target_seq: u64,
        image_indexes: Vec<usize>,
    },
    SubagentCatalogAdded {
        entry: SubagentCatalogEntryDto,
    },
    TeamTaskUpdated {
        snapshot: TeamTaskDto,
    },
    SessionEndSeed {
        inherited: bool,
    },
    WorkspaceRootChanged {
        workspace_root: String,
    },
    PluginCustom {
        plugin_id: String,
        event_type: String,
        #[ts(type = "unknown")]
        payload: Value,
    },
    Unknown {
        event_type: String,
        #[ts(type = "unknown")]
        raw: Value,
    },
}

impl SessionEventPayloadDto {
    pub fn event_type_tag(&self) -> &'static str {
        match self {
            Self::TurnStart { .. } => "turn_start",
            Self::TurnEnd { .. } => "turn_end",
            Self::StepStart { .. } => "step_start",
            Self::StepEnd { .. } => "step_end",
            Self::RequestHeader { .. } => "request_header",
            Self::RequestContext { .. } => "request_context",
            Self::SystemMessage { .. } => "system_message",
            Self::UserMessage { .. } => "user_message",
            Self::AssistantMessage { .. } => "assistant_message",
            Self::AssistantAttempt { .. } => "assistant_attempt",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::ToolPtcDispatch { .. } => "tool_ptc_dispatch",
            Self::InboxSpliced { .. } => "inbox_spliced",
            Self::CompactionStart { .. } => "compaction_start",
            Self::CompactionSummary { .. } => "compaction_summary",
            Self::CompactionEnd { .. } => "compaction_end",
            Self::ImageOffload { .. } => "image_offload",
            Self::SubagentCatalogAdded { .. } => "subagent_catalog_added",
            Self::TeamTaskUpdated { .. } => "team_task_updated",
            Self::SessionEndSeed { .. } => "session_end_seed",
            Self::WorkspaceRootChanged { .. } => "workspace_root_changed",
            Self::PluginCustom { .. } => "plugin_custom",
            Self::Unknown { .. } => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionEventDto {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub ignorable: bool,
    #[ts(type = "number")]
    pub seq: u64,
    #[ts(type = "number")]
    pub timestamp_ms: u64,
    pub event_type: String,
    pub text: Option<String>,
    pub payload: SessionEventPayloadDto,
}
