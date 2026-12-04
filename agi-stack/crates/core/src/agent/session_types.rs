//! Event-sourced Session vocabulary types (ADR-0013).

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type SessionSeq = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SurfaceOp {
    Append,
    Replace {
        start_seq: SessionSeq,
        end_seq: SessionSeq,
        shadowed_seqs: Vec<SessionSeq>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentBlock {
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    User,
    Injected {
        producer: String,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactStreamFrame {
    TextDelta { text: String },
    ThinkingDelta { text: String },
    ToolCallDelta { call_id: String, delta: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallSpec {
    pub call_id: String,
    pub name: String,
    pub raw_arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolErrorInfo {
    pub name: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochHeader {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderReason {
    Initial,
    Resume,
    Change,
    Series,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    Completed,
    Aborted,
    Error,
    MaxSteps,
    Refusal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxTarget {
    NextTurn,
    NextStep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedInput {
    pub message_id: String,
    pub content: Vec<ContentBlock>,
    pub source: MessageSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCatalogEntry {
    pub child_session_id: String,
    pub parent_session_id: String,
    pub name: String,
    pub mode: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamTaskStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamTaskSnapshot {
    pub id: String,
    pub revision: u64,
    pub subject: String,
    pub description: String,
    pub status: TeamTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub write_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SessionEventPayload {
    TurnStart {
        turn: u32,
    },
    TurnEnd {
        turn: u32,
        reason: TurnEndReason,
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
        header: EpochHeader,
        reason: HeaderReason,
        #[serde(default)]
        starts_series: bool,
    },
    SystemMessage {
        turn: u32,
        step: u32,
        content: Vec<ContentBlock>,
        source_id: String,
        #[serde(default)]
        reset: bool,
    },
    UserMessage {
        message_id: String,
        content: Vec<ContentBlock>,
        source: MessageSource,
    },
    AssistantMessage {
        turn: u32,
        step: u32,
        content: Vec<ContentBlock>,
        #[serde(default)]
        tool_calls: Vec<ToolCallSpec>,
        #[serde(default)]
        stream: Vec<CompactStreamFrame>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
        #[serde(default)]
        interrupted: bool,
    },
    AssistantAttempt {
        turn: u32,
        step: u32,
        stream: Vec<CompactStreamFrame>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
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
        content: Vec<ContentBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ToolErrorInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<Value>,
    },
    ToolPtcDispatch {
        parent_call_id: String,
        sub_call_id: String,
        name: String,
        is_error: bool,
        content: Vec<ContentBlock>,
    },
    InboxSpliced {
        target: InboxTarget,
        start: usize,
        delete_count: usize,
        inserted: Vec<QueuedInput>,
    },
    CompactionStart {
        compaction_id: String,
        turn: Option<u32>,
    },
    CompactionSummary {
        compaction_id: String,
        shadowed_range: (SessionSeq, SessionSeq),
        shadowed_seqs: Vec<SessionSeq>,
        shadowed_tokens: u64,
        provider: String,
        model: String,
    },
    CompactionEnd {
        compaction_id: String,
        turn: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    ImageOffload {
        target_seq: SessionSeq,
        image_indexes: Vec<usize>,
    },
    SubagentCatalogAdded {
        entry: SubagentCatalogEntry,
    },
    TeamTaskUpdated {
        snapshot: TeamTaskSnapshot,
    },
    SessionEndSeed {
        inherited: bool,
    },
    Unknown {
        event_type: String,
        raw: Value,
    },
}

impl SessionEventPayload {
    pub fn is_surface_event(&self) -> bool {
        matches!(
            self,
            Self::SystemMessage { .. }
                | Self::UserMessage { .. }
                | Self::AssistantMessage { .. }
                | Self::ToolResult { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    pub seq: SessionSeq,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignorable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_op: Option<SurfaceOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_event_seqs: Vec<SessionSeq>,
    #[serde(default)]
    pub generation_digest: String,
    pub payload: SessionEventPayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedModelMessage {
    pub seq: SessionSeq,
    pub role: DerivedRole,
    pub content: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default)]
    pub is_error: bool,
}
