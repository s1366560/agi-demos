//! Projection DTOs, checkpoint contracts, and `ProjectionUnit` trait (ADR-0018).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::session::{
    CompactStreamFrame, EpochHeader, RequestContext, SessionEventEnvelope, SessionSeq,
    SubagentCatalogEntry, TeamTaskSnapshot, TokenUsage, TurnEndReason,
};
use crate::agent::team_task_board::{TeamTaskBoard, WriteScopeWarning};
use crate::agent::tool_pipeline::ToolCardView;

use super::inbox::SessionInboxSnapshot;

/// Current wire/storage schema version of [`ProjectionCheckpoint`].
pub const PROJECTION_CHECKPOINT_SCHEMA_VERSION: u32 = 1;

/// Current state version of [`BuiltinProjectionCheckpoint`].
pub const BUILTIN_PROJECTION_STATE_VERSION: u32 = 1;

fn default_checkpoint_schema_version() -> u32 {
    PROJECTION_CHECKPOINT_SCHEMA_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum AssistantStreamFrame {
    Start {
        turn: u32,
        step: u32,
    },
    Chunk {
        turn: u32,
        step: u32,
        delta: CompactStreamFrame,
    },
    End {
        turn: u32,
        step: u32,
        interrupted: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCardStatus {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtcDispatchProjection {
    pub sub_call_id: String,
    pub name: String,
    pub is_error: bool,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCardProjection {
    pub call_id: String,
    pub name: String,
    pub turn: u32,
    pub step: u32,
    pub status: ToolCardStatus,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ToolCardView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ptc_dispatches: Vec<PtcDispatchProjection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProjectionsSnapshot {
    pub session_id: String,
    pub event_count: usize,
    pub active_surface_count: usize,
    pub current_turn: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_header: Option<EpochHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context: Option<RequestContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    pub total_usage: TokenUsage,
    pub team_tasks: Vec<TeamTaskSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scope_warnings: Vec<WriteScopeWarning>,
    pub subagent_catalog: Vec<SubagentCatalogEntry>,
    pub tool_cards: Vec<ToolCardProjection>,
    pub pending_inbox_next_turn: usize,
    pub pending_inbox_next_step: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_compaction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_end_reason: Option<TurnEndReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_hitl_calls: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom_views: BTreeMap<String, Value>,
}

/// Pluggable pure projection unit mirroring DSH `ProjectionDefinition<K, S>`.
pub trait ProjectionUnit: Send + Sync {
    fn key(&self) -> &str;
    fn state_version(&self) -> u32;
    fn include_in_summary(&self) -> bool {
        true
    }
    fn init(&self, session_id: &str, inherited_event_count: u64) -> Value;
    fn apply_event(&self, state: Value, event: &SessionEventEnvelope) -> Value;
    fn view(&self, state: &Value) -> Value {
        state.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionCheckpointRow {
    pub state_version: u32,
    pub as_of_seq: SessionSeq,
    pub state: Value,
}

/// Serialized builtin fold state persisted inside [`ProjectionCheckpoint`].
///
/// The internal `card_index` lookup map is intentionally excluded and rebuilt
/// deterministically from `cards` during restore so tampered checkpoints can
/// never cause out-of-bounds indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinProjectionCheckpoint {
    pub state_version: u32,
    /// Number of folded events (`0` = empty; `K` = events `0..K` folded).
    pub next_seq: SessionSeq,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_surface_count: Option<usize>,
    pub current_turn: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_header: Option<EpochHeader>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_context: Option<RequestContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    pub total_usage: TokenUsage,
    pub task_board: TeamTaskBoard,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_catalog: Vec<SubagentCatalogEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<ToolCardProjection>,
    #[serde(default)]
    pub inbox: SessionInboxSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_compaction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_end_reason: Option<TurnEndReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_hitl_calls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionCheckpoint {
    #[serde(default = "default_checkpoint_schema_version")]
    pub schema_version: u32,
    pub session_id: String,
    #[serde(default)]
    pub inherited_event_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<BuiltinProjectionCheckpoint>,
    #[serde(default)]
    pub rows: BTreeMap<String, ProjectionCheckpointRow>,
}

impl Default for ProjectionCheckpoint {
    fn default() -> Self {
        Self {
            schema_version: PROJECTION_CHECKPOINT_SCHEMA_VERSION,
            session_id: String::new(),
            inherited_event_count: 0,
            builtin: None,
            rows: BTreeMap::new(),
        }
    }
}

impl ProjectionCheckpoint {
    /// Exclusive next sequence watermark covered by this checkpoint
    /// (`0` for an empty session; `K` when events `0..K` are folded).
    pub fn next_seq(&self) -> SessionSeq {
        let builtin_next = self.builtin.as_ref().map_or(0, |b| b.next_seq);
        let rows_next = self
            .rows
            .values()
            .map(|row| row.as_of_seq.saturating_add(1))
            .max()
            .unwrap_or(0);
        builtin_next.max(rows_next)
    }

    /// Inclusive 0-based last folded event sequence, or `None` if empty.
    pub fn last_seq(&self) -> Option<SessionSeq> {
        self.next_seq().checked_sub(1)
    }
}
