//! Event-sourced Session vocabulary types (ADR-0013).

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type SessionSeq = u64;

/// A local network-policy rejection, never an upstream message or URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("SSRF_DENIED: code={code}; provider={provider}; diag={diagnostic_id}")]
pub struct ModelNetworkError {
    pub code: String,
    pub provider: String,
    pub diagnostic_id: String,
}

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
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        #[serde(default)]
        redacted: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    User,
    Injected {
        producer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        form: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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

impl MessageSource {
    pub fn injected(producer: impl Into<String>) -> Self {
        Self::Injected {
            producer: producer.into(),
            form: None,
            metadata: None,
        }
    }

    pub fn injected_structured(
        producer: impl Into<String>,
        form: impl Into<String>,
        metadata: Value,
    ) -> Self {
        Self::Injected {
            producer: producer.into(),
            form: Some(form.into()),
            metadata: Some(metadata),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CompactStreamFrame {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolCallDelta {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        delta: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheControlHint {
    SystemPrefix,
    ToolDefinitions,
    LastUserTurn,
}

pub const DEFAULT_TENANT_ID: &str = "default";

fn default_tenant_id() -> String {
    DEFAULT_TENANT_ID.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionVisibility {
    #[default]
    Tenant,
    PluginPrivate {
        plugin_id: String,
        user_id: String,
    },
    LegacyUnresolved,
}

impl SessionVisibility {
    pub fn is_public(&self) -> bool {
        matches!(self, Self::Tenant)
    }
}

/// Selection resolved by the workspace authority at session creation.
/// Order defines both the primary root and labels for duplicate folder names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorkspaceBinding {
    pub workspace_id: String,
    pub revision: u32,
    pub folders: Vec<SessionWorkspaceFolder>,
}

impl SessionWorkspaceBinding {
    /// An explicit empty grant is durable. An absent grant permits legacy
    /// sessions to use the current mounts. Real selections require a
    /// nonempty ID, a nonzero revision and at least one verified folder.
    pub fn no_workspace() -> Self {
        Self {
            workspace_id: String::new(),
            revision: 0,
            folders: Vec::new(),
        }
    }

    pub fn is_no_workspace(&self) -> bool {
        self.workspace_id.is_empty() && self.revision == 0 && self.folders.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorkspaceFolder {
    pub source_root: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHeader {
    #[serde(default, skip_serializing_if = "SessionVisibility::is_public")]
    pub visibility: SessionVisibility,
    pub session_id: String,
    #[serde(default = "default_tenant_id")]
    pub tenant_id: String,
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub inherited_event_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_binding: Option<SessionWorkspaceBinding>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetaUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallSpec {
    pub call_id: String,
    pub name: String,
    pub raw_arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffect {
    None,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolErrorInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<ToolEffect>,
    pub name: String,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl ToolErrorInfo {
    /// Old interruption records have no effect metadata and must stay isolated.
    pub fn outcome_unknown(&self) -> bool {
        self.effect == Some(ToolEffect::Unknown)
            || matches!(
                self.code.as_str(),
                "TOOL_CALL_INTERRUPTED" | "TOOL_OUTCOME_UNKNOWN"
            )
            || (self.effect.is_none()
                && matches!(
                    self.code.as_str(),
                    "TOOL_TIMEOUT" | "TOOL_CANCELLED" | "EXECUTION_FAILED"
                ))
    }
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
    AwaitingHuman,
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

impl QueuedInput {
    /// A managed child pause is a notice for the parent, not a user prompt.
    pub fn is_subagent_pause_notice(&self) -> bool {
        matches!(&self.source, MessageSource::Injected { producer, .. } if producer == "runtime-subagent")
            && self.message_id.starts_with("sub-pause-v1:")
    }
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

mod session_wire;

/// This one declaration drives both serde and the known-variant guard. An
/// invalid body for a known tag can never fall back to opaque future storage.
macro_rules! session_payloads {
    ($($tag:literal => $name:ident $body:tt,)*) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(tag = "type", content = "data")]
        pub enum SessionEventPayload {
            $(#[serde(rename = $tag)] $name $body,)*
            /// An unrecognized wire event admitted only by the envelope decoder.
            #[serde(skip)]
            FutureWire(FutureSessionPayload),
        }

        fn known_payload_tag(tag: &str) -> bool {
            matches!(tag, $($tag)|*)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestContext {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FutureSessionPayload(Value);

impl FutureSessionPayload {
    pub fn wire(&self) -> &Value {
        &self.0
    }
}

session_payloads! {
"turn_start" => TurnStart {
    turn: u32,
},
"turn_end" => TurnEnd {
    turn: u32,
    reason: TurnEndReason,
},
"step_start" => StepStart {
    turn: u32,
    step: u32,
},
"step_end" => StepEnd {
    turn: u32,
    step: u32,
},
"request_header" => RequestHeader {
    header: EpochHeader,
    reason: HeaderReason,
    #[serde(default)]
    starts_series: bool,
},
"request_context" => RequestContext {
    provider: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
},
"system_message" => SystemMessage {
    turn: u32,
    step: u32,
    content: Vec<ContentBlock>,
    source_id: String,
    #[serde(default)]
    reset: bool,
},
"user_message" => UserMessage {
    message_id: String,
    content: Vec<ContentBlock>,
    source: MessageSource,
},
"assistant_message" => AssistantMessage {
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
"assistant_attempt" => AssistantAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diagnostic_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network_error: Option<ModelNetworkError>,
    turn: u32,
    step: u32,
    stream: Vec<CompactStreamFrame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usage: Option<TokenUsage>,
},
"tool_call" => ToolCall {
    turn: u32,
    step: u32,
    call_id: String,
    name: String,
    raw_arguments: String,
},
"tool_result" => ToolResult {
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
"tool_ptc_dispatch" => ToolPtcDispatch {
    parent_call_id: String,
    sub_call_id: String,
    name: String,
    is_error: bool,
    content: Vec<ContentBlock>,
},
"inbox_spliced" => InboxSpliced {
    target: InboxTarget,
    start: usize,
    delete_count: usize,
    inserted: Vec<QueuedInput>,
},
"compaction_start" => CompactionStart {
    compaction_id: String,
    turn: Option<u32>,
},
"compaction_summary" => CompactionSummary {
    compaction_id: String,
    shadowed_range: (SessionSeq, SessionSeq),
    shadowed_seqs: Vec<SessionSeq>,
    shadowed_tokens: u64,
    provider: String,
    model: String,
},
"compaction_end" => CompactionEnd {
    compaction_id: String,
    turn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
},
"image_offload" => ImageOffload {
    target_seq: SessionSeq,
    image_indexes: Vec<usize>,
},
"subagent_catalog_added" => SubagentCatalogAdded {
    entry: SubagentCatalogEntry,
},
"team_task_updated" => TeamTaskUpdated {
    snapshot: TeamTaskSnapshot,
},
"session_end_seed" => SessionEndSeed {
    inherited: bool,
},
"workspace_root_changed" => WorkspaceRootChanged {
    workspace_root: String,
},
"plugin_custom" => PluginCustom {
    plugin_id: String,
    event_type: String,
    payload: Value,
},
"unknown" => Unknown {
    event_type: String,
    raw: Value,
},
}

impl SessionEventPayload {
    pub(super) fn content_blocks(&self) -> &[ContentBlock] {
        match self {
            Self::SystemMessage { content, .. }
            | Self::UserMessage { content, .. }
            | Self::AssistantMessage { content, .. }
            | Self::ToolResult { content, .. } => content,
            _ => &[],
        }
    }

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEventEnvelope {
    pub seq: SessionSeq,
    pub timestamp_ms: u64,
    pub ignorable: bool,
    pub surface_op: Option<SurfaceOp>,
    pub source_event_seqs: Vec<SessionSeq>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_call_delta_deserializes_with_and_without_name() {
        let legacy: CompactStreamFrame = serde_json::from_str(
            r#"{"kind":"tool_call_delta","call_id":"c1","delta":"{\"path\":\"a.rs\"}"}"#,
        )
        .expect("legacy json without name must deserialize");
        assert_eq!(
            legacy,
            CompactStreamFrame::ToolCallDelta {
                call_id: "c1".into(),
                name: None,
                delta: r#"{"path":"a.rs"}"#.into(),
            }
        );

        let named = CompactStreamFrame::ToolCallDelta {
            call_id: "c2".into(),
            name: Some("read".into()),
            delta: String::new(),
        };
        let encoded = serde_json::to_string(&named).expect("serialize named delta");
        assert!(encoded.contains(r#""name":"read""#));
        let decoded: CompactStreamFrame = serde_json::from_str(&encoded).expect("roundtrip");
        assert_eq!(decoded, named);
    }

    #[test]
    fn content_block_thinking_serde_roundtrip_and_defaults() {
        let signed = ContentBlock::Thinking {
            text: "plan step 1".into(),
            signature: Some("sig_1".into()),
            redacted: false,
        };
        let signed_json = serde_json::to_string(&signed).expect("serialize signed thinking");
        assert!(signed_json.contains(r#""kind":"thinking""#));
        assert!(signed_json.contains(r#""signature":"sig_1""#));
        assert!(signed_json.contains(r#""redacted":false"#));
        let decoded_signed: ContentBlock =
            serde_json::from_str(&signed_json).expect("deserialize signed thinking");
        assert_eq!(decoded_signed, signed);

        let unsigned = ContentBlock::Thinking {
            text: "reasoning trace".into(),
            signature: None,
            redacted: false,
        };
        let unsigned_json = serde_json::to_string(&unsigned).expect("serialize unsigned thinking");
        assert!(!unsigned_json.contains("signature"));
        let decoded_unsigned: ContentBlock =
            serde_json::from_str(&unsigned_json).expect("deserialize unsigned thinking");
        assert_eq!(decoded_unsigned, unsigned);

        let redacted = ContentBlock::Thinking {
            text: "opaque_b64".into(),
            signature: None,
            redacted: true,
        };
        let redacted_json = serde_json::to_string(&redacted).expect("serialize redacted thinking");
        assert!(redacted_json.contains(r#""redacted":true"#));
        let decoded_redacted: ContentBlock =
            serde_json::from_str(&redacted_json).expect("deserialize redacted thinking");
        assert_eq!(decoded_redacted, redacted);

        let minimal: ContentBlock = serde_json::from_str(r#"{"kind":"thinking","text":"legacy"}"#)
            .expect("deserialize minimal thinking");
        assert_eq!(
            minimal,
            ContentBlock::Thinking {
                text: "legacy".into(),
                signature: None,
                redacted: false,
            }
        );
    }
}
