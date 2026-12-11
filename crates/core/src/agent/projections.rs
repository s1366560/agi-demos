//! SessionProjectionRegistry: deterministic fold of SessionLog events into
//! UI/client state snapshots (task board, usage, header, subagents, tool cards, inbox)
//! alongside the transient AssistantStreamFrame (ADR-0018).

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::session::{
    CompactStreamFrame, ContentBlock, EpochHeader, InboxTarget, QueuedInput, SessionEventEnvelope,
    SessionEventPayload, SessionLog, SessionSeq, SubagentCatalogEntry, TeamTaskSnapshot,
    TokenUsage, TurnEndReason,
};
use crate::agent::team_task_board::{TeamTaskBoard, WriteScopeWarning};
use crate::agent::tool_pipeline::ToolCardView;
use crate::ports::{CoreError, CoreResult};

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionCheckpoint {
    pub session_id: String,
    pub rows: BTreeMap<String, ProjectionCheckpointRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionInboxSnapshot {
    pub next_turn: Vec<QueuedInput>,
    pub next_step: Vec<QueuedInput>,
}

pub fn fold_session_inbox(session: &SessionLog) -> CoreResult<SessionInboxSnapshot> {
    let mut snap = SessionInboxSnapshot::default();
    for event in session.iter_events() {
        apply_inbox_event(&mut snap, event)?;
    }
    Ok(snap)
}

fn apply_inbox_event(
    snap: &mut SessionInboxSnapshot,
    event: &SessionEventEnvelope,
) -> CoreResult<()> {
    if let SessionEventPayload::InboxSpliced {
        target,
        start,
        delete_count,
        inserted,
    } = &event.payload
    {
        let lane = match target {
            InboxTarget::NextTurn => &mut snap.next_turn,
            InboxTarget::NextStep => &mut snap.next_step,
        };
        let end = start.saturating_add(*delete_count);
        if *start > lane.len() || end > lane.len() {
            return Err(CoreError::Storage(
                "inbox splice bounds exceed active lane".into(),
            ));
        }
        lane.splice(*start..end, inserted.iter().cloned());
    }
    Ok(())
}

pub fn enqueue_session_input(
    session: &mut SessionLog,
    target: InboxTarget,
    input: QueuedInput,
    timestamp_ms: u64,
) -> CoreResult<()> {
    let snap = fold_session_inbox(session)?;
    let duplicate = snap
        .next_turn
        .iter()
        .chain(snap.next_step.iter())
        .any(|existing| existing.message_id == input.message_id);
    if duplicate {
        return Ok(());
    }
    let start = match target {
        InboxTarget::NextTurn => snap.next_turn.len(),
        InboxTarget::NextStep => snap.next_step.len(),
    };
    session.append(
        SessionEventPayload::InboxSpliced {
            target,
            start,
            delete_count: 0,
            inserted: vec![input],
        },
        timestamp_ms,
        None,
        vec![],
        "",
        false,
    )?;
    Ok(())
}

pub fn claim_session_step_batch(
    session: &mut SessionLog,
    is_turn_start: bool,
    timestamp_ms: u64,
) -> CoreResult<Vec<QueuedInput>> {
    let snap = fold_session_inbox(session)?;
    let mut batch = Vec::new();
    if is_turn_start && !snap.next_turn.is_empty() {
        batch.push(snap.next_turn[0].clone());
        session.append(
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextTurn,
                start: 0,
                delete_count: 1,
                inserted: vec![],
            },
            timestamp_ms,
            None,
            vec![],
            "",
            false,
        )?;
    }
    if !snap.next_step.is_empty() {
        let len = snap.next_step.len();
        batch.extend(snap.next_step);
        session.append(
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextStep,
                start: 0,
                delete_count: len,
                inserted: vec![],
            },
            timestamp_ms,
            None,
            vec![],
            "",
            false,
        )?;
    }
    Ok(batch)
}

#[derive(Debug, Default, Clone)]
struct BuiltinFoldState {
    next_seq: SessionSeq,
    inherited_event_count: u64,
    current_turn: u32,
    active_header: Option<EpochHeader>,
    total_usage: TokenUsage,
    task_board: TeamTaskBoard,
    subagent_catalog: Vec<SubagentCatalogEntry>,
    cards: Vec<ToolCardProjection>,
    card_index: BTreeMap<String, usize>,
    inbox: SessionInboxSnapshot,
    open_compaction: Option<String>,
    last_turn_end_reason: Option<TurnEndReason>,
    pending_hitl_calls: Vec<String>,
}

impl BuiltinFoldState {
    fn advance(&mut self, session: &SessionLog) -> CoreResult<()> {
        let len = session.next_seq();
        if self.next_seq > len || self.inherited_event_count != session.inherited_event_count() {
            *self = Self::default();
            self.inherited_event_count = session.inherited_event_count();
        }
        while self.next_seq < len {
            let seq = self.next_seq;
            if let Some(event) = session.event(seq) {
                self.apply_one(event)?;
            }
            self.next_seq += 1;
        }
        Ok(())
    }

    fn apply_one(&mut self, event: &SessionEventEnvelope) -> CoreResult<()> {
        apply_inbox_event(&mut self.inbox, event)?;
        match &event.payload {
            SessionEventPayload::TurnStart { turn } => {
                self.current_turn = (*turn).max(self.current_turn);
                self.last_turn_end_reason = None;
                self.pending_hitl_calls.clear();
            }
            SessionEventPayload::TurnEnd { reason, .. } => {
                self.last_turn_end_reason = Some(*reason);
                if *reason != TurnEndReason::AwaitingHuman {
                    self.pending_hitl_calls.clear();
                }
            }
            SessionEventPayload::RequestHeader { header, .. } => {
                self.active_header = Some(header.clone());
            }
            SessionEventPayload::AssistantMessage { usage: Some(u), .. }
            | SessionEventPayload::AssistantAttempt { usage: Some(u), .. } => {
                self.total_usage.prompt_tokens = self
                    .total_usage
                    .prompt_tokens
                    .saturating_add(u.prompt_tokens);
                self.total_usage.completion_tokens = self
                    .total_usage
                    .completion_tokens
                    .saturating_add(u.completion_tokens);
                self.total_usage.cached_tokens = self
                    .total_usage
                    .cached_tokens
                    .saturating_add(u.cached_tokens);
                self.total_usage.cache_write_tokens = self
                    .total_usage
                    .cache_write_tokens
                    .saturating_add(u.cache_write_tokens);
            }
            SessionEventPayload::ToolCall {
                turn,
                step,
                call_id,
                name,
                ..
            } => {
                let idx = self.cards.len();
                self.card_index.insert(call_id.clone(), idx);
                self.cards.push(ToolCardProjection {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    turn: *turn,
                    step: *step,
                    status: ToolCardStatus::Running,
                    is_error: false,
                    view: None,
                    ptc_dispatches: Vec::new(),
                });
            }
            SessionEventPayload::ToolResult {
                call_id,
                is_error,
                error,
                meta,
                ..
            } => {
                if let Some(&idx) = self.card_index.get(call_id) {
                    self.cards[idx].is_error = *is_error;
                    self.cards[idx].status = if *is_error {
                        ToolCardStatus::Failed
                    } else {
                        ToolCardStatus::Succeeded
                    };
                    if let Some(m) = meta {
                        if let Ok(view) = serde_json::from_value::<ToolCardView>(m.clone()) {
                            self.cards[idx].view = Some(view);
                        }
                    }
                }
                if error
                    .as_ref()
                    .is_some_and(|e| e.code == "APPROVAL_REQUIRED" || e.code == "AWAITING_HUMAN")
                {
                    if !self.pending_hitl_calls.contains(call_id) {
                        self.pending_hitl_calls.push(call_id.clone());
                    }
                } else {
                    self.pending_hitl_calls.retain(|c| c != call_id);
                }
            }
            SessionEventPayload::ToolPtcDispatch {
                parent_call_id,
                sub_call_id,
                name,
                is_error,
                content,
            } => {
                if let Some(&idx) = self.card_index.get(parent_call_id) {
                    let preview = first_block_preview(content);
                    self.cards[idx].ptc_dispatches.push(PtcDispatchProjection {
                        sub_call_id: sub_call_id.clone(),
                        name: name.clone(),
                        is_error: *is_error,
                        preview,
                    });
                }
            }
            SessionEventPayload::SubagentCatalogAdded { entry } => {
                self.subagent_catalog.push(entry.clone());
            }
            SessionEventPayload::TeamTaskUpdated { snapshot } => {
                // Respect fork-prefix isolation and TeamTaskBoard CAS/DAG invariants.
                if event.seq >= self.inherited_event_count {
                    let expected = self.task_board.task(&snapshot.id).map(|t| t.revision);
                    self.task_board
                        .compare_and_set(expected, snapshot.clone())?;
                }
            }
            SessionEventPayload::CompactionStart { compaction_id, .. } => {
                self.open_compaction = Some(compaction_id.clone());
            }
            SessionEventPayload::CompactionEnd { compaction_id, .. } => {
                if self.open_compaction.as_deref() == Some(compaction_id.as_str()) {
                    self.open_compaction = None;
                }
            }
            SessionEventPayload::SessionEndSeed { .. } => {
                self.open_compaction = None;
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct UnitCell {
    state_version: u32,
    next_seq: SessionSeq,
    state: Value,
}

/// Incremental, watermark-cached session projection registry supporting
/// plugin-registered `ProjectionUnit`s and persisted checkpoints (ADR-0018).
#[derive(Default)]
pub struct SessionProjectionRegistry {
    units: BTreeMap<String, Arc<dyn ProjectionUnit>>,
    builtin_cache: BTreeMap<String, BuiltinFoldState>,
    unit_cache: BTreeMap<String, BTreeMap<String, UnitCell>>,
}

impl SessionProjectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_unit(&mut self, unit: Arc<dyn ProjectionUnit>) -> CoreResult<()> {
        let key = unit.key().trim().to_string();
        if key.is_empty() {
            return Err(CoreError::Plan(
                "projection unit key cannot be empty".into(),
            ));
        }
        if let Some(existing) = self.units.get(&key) {
            if existing.state_version() != unit.state_version() {
                return Err(CoreError::Plan(format!(
                    "projection unit {key} version mismatch: existing={} new={}",
                    existing.state_version(),
                    unit.state_version()
                )));
            }
        }
        self.units.insert(key, unit);
        Ok(())
    }

    pub fn unregister_unit(&mut self, key: &str) -> bool {
        self.units.remove(key).is_some()
    }

    pub fn summary_keys(&self) -> Vec<String> {
        self.units
            .values()
            .filter(|u| u.include_in_summary())
            .map(|u| u.key().to_string())
            .collect()
    }

    /// Incremental O(new) snapshot folding only events appended since the last
    /// watermark for `session.id()` without flattening `EventJournal` segments.
    pub fn snapshot(&mut self, session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let sid = session.id().to_string();
        let state = self.builtin_cache.entry(sid.clone()).or_default();
        state.advance(session)?;

        let mut custom_views = BTreeMap::new();
        let unit_cells = self.unit_cache.entry(sid.clone()).or_default();
        for (key, unit) in &self.units {
            let cell = unit_cells.entry(key.clone()).or_insert_with(|| UnitCell {
                state_version: unit.state_version(),
                next_seq: 0,
                state: unit.init(session.id(), session.inherited_event_count()),
            });
            if cell.state_version != unit.state_version() || cell.next_seq > session.next_seq() {
                *cell = UnitCell {
                    state_version: unit.state_version(),
                    next_seq: 0,
                    state: unit.init(session.id(), session.inherited_event_count()),
                };
            }
            while cell.next_seq < session.next_seq() {
                if let Some(ev) = session.event(cell.next_seq) {
                    let prev = std::mem::replace(&mut cell.state, Value::Null);
                    cell.state = unit.apply_event(prev, ev);
                }
                cell.next_seq += 1;
            }
            custom_views.insert(key.clone(), unit.view(&cell.state));
        }

        let state = &self.builtin_cache[&sid];
        Ok(SessionProjectionsSnapshot {
            session_id: sid,
            event_count: session.next_seq() as usize,
            active_surface_count: session.surface().nodes().len(),
            current_turn: state.current_turn,
            active_header: state.active_header.clone(),
            total_usage: state.total_usage.clone(),
            team_tasks: state.task_board.visible().cloned().collect(),
            write_scope_warnings: state.task_board.write_scope_warnings(),
            subagent_catalog: state.subagent_catalog.clone(),
            tool_cards: state.cards.clone(),
            pending_inbox_next_turn: state.inbox.next_turn.len(),
            pending_inbox_next_step: state.inbox.next_step.len(),
            interrupted_compaction: state.open_compaction.clone(),
            last_turn_end_reason: state.last_turn_end_reason,
            pending_hitl_calls: state.pending_hitl_calls.clone(),
            custom_views,
        })
    }

    pub fn checkpoint(&mut self, session: &SessionLog) -> CoreResult<ProjectionCheckpoint> {
        let _ = self.snapshot(session)?;
        let mut rows = BTreeMap::new();
        if let Some(cells) = self.unit_cache.get(session.id()) {
            for (key, cell) in cells {
                if cell.next_seq > 0 {
                    rows.insert(
                        key.clone(),
                        ProjectionCheckpointRow {
                            state_version: cell.state_version,
                            as_of_seq: cell.next_seq - 1,
                            state: cell.state.clone(),
                        },
                    );
                }
            }
        }
        Ok(ProjectionCheckpoint {
            session_id: session.id().to_string(),
            rows,
        })
    }

    /// Lowest seq offset required to restore all registered units from `checkpoint`
    /// using the one-below anchor invariant (DSH `restoreFloor`).
    pub fn restore_floor(&self, checkpoint: &ProjectionCheckpoint) -> SessionSeq {
        let mut floor: Option<SessionSeq> = None;
        for (key, unit) in &self.units {
            match checkpoint.rows.get(key) {
                Some(row) if row.state_version == unit.state_version() => {
                    let anchor = row.as_of_seq;
                    floor = Some(floor.map_or(anchor, |f| f.min(anchor)));
                }
                _ => return 0,
            }
        }
        floor.unwrap_or(0)
    }

    /// Stateless one-shot convenience wrapper over a fresh registry.
    pub fn project(session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let mut reg = Self::new();
        reg.snapshot(session)
    }
}

fn first_block_preview(blocks: &[ContentBlock]) -> String {
    match blocks.first() {
        Some(ContentBlock::Text { text }) => text.chars().take(120).collect(),
        Some(ContentBlock::SpillPreview { preview, .. }) => preview.chars().take(120).collect(),
        Some(ContentBlock::Thinking { text, redacted, .. }) => {
            if *redacted {
                "[redacted thinking]".to_string()
            } else {
                text.chars().take(120).collect()
            }
        }
        Some(other) => serde_json::to_string(other)
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::compaction::{
        compact_balanced_region, CompactionRequest, CompactionSummarizerPort,
    };
    use crate::agent::session::{
        HeaderReason, MessageSource, SessionEventEnvelope, SessionPersistencePort, SurfaceOp,
        ToolCallSpec,
    };
    use async_trait::async_trait;
    use std::sync::Mutex;

    #[derive(Default)]
    struct TestPersistence {
        events: Mutex<BTreeMap<String, Vec<SessionEventEnvelope>>>,
    }

    #[async_trait]
    impl SessionPersistencePort for TestPersistence {
        async fn append_events(
            &self,
            session_id: &str,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            self.events
                .lock()
                .unwrap()
                .entry(session_id.to_string())
                .or_default()
                .extend(events.iter().cloned());
            Ok(())
        }

        async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
            Ok(self
                .events
                .lock()
                .unwrap()
                .get(session_id)
                .cloned()
                .unwrap_or_default())
        }

        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            Ok(self.events.lock().unwrap().keys().cloned().collect())
        }
    }

    struct FixedSummary;
    #[async_trait]
    impl CompactionSummarizerPort for FixedSummary {
        async fn summarize(
            &self,
            _: &[crate::agent::session::DerivedModelMessage],
        ) -> CoreResult<String> {
            Ok("compacted summary".into())
        }
    }

    #[test]
    fn projection_preserves_tool_cards_and_usage_across_compaction() {
        let mut s = SessionLog::new("s-proj");
        s.append(
            SessionEventPayload::TurnStart { turn: 1 },
            1,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::RequestHeader {
                header: EpochHeader {
                    provider: "openai".into(),
                    model: "gpt".into(),
                    reasoning_effort: None,
                    max_tokens: None,
                    tool_names: vec!["read".into()],
                },
                reason: HeaderReason::Initial,
                starts_series: true,
            },
            2,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::UserMessage {
                message_id: "u1".into(),
                content: vec![ContentBlock::Text { text: "hi".into() }],
                source: MessageSource::User,
            },
            3,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        let a_seq = s
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 1,
                    step: 1,
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c1".into(),
                        name: "read".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cached_tokens: 2,
                        cache_write_tokens: 0,
                    }),
                    interrupted: false,
                },
                4,
                Some(SurfaceOp::Append),
                vec![],
                "",
                false,
            )
            .unwrap()
            .seq;
        s.append(
            SessionEventPayload::ToolCall {
                turn: 1,
                step: 1,
                call_id: "c1".into(),
                name: "read".into(),
                raw_arguments: "{}".into(),
            },
            5,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        let r_seq = s
            .append(
                SessionEventPayload::ToolResult {
                    turn: 1,
                    step: 1,
                    call_id: "c1".into(),
                    is_error: false,
                    content: vec![ContentBlock::Text { text: "ok".into() }],
                    error: None,
                    meta: Some(
                        serde_json::to_value(ToolCardView::Generic {
                            title: "read".into(),
                            summary: Some("2 bytes".into()),
                        })
                        .unwrap(),
                    ),
                },
                6,
                Some(SurfaceOp::Append),
                vec![],
                "",
                false,
            )
            .unwrap()
            .seq;
        s.append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Completed,
            },
            7,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

        let before = SessionProjectionRegistry::project(&s).unwrap();
        assert_eq!(before.tool_cards.len(), 1);
        assert_eq!(before.tool_cards[0].status, ToolCardStatus::Succeeded);
        assert_eq!(before.total_usage.prompt_tokens, 10);

        let store = TestPersistence::default();
        futures::executor::block_on(store.append_events("s-proj", s.events())).unwrap();
        futures::executor::block_on(compact_balanced_region(
            &mut s,
            &store,
            &FixedSummary,
            CompactionRequest {
                id: "cmp-1",
                start_seq: a_seq,
                end_seq: r_seq,
                turn: Some(1),
                timestamp_ms: 8,
                provider: "openai",
                model: "gpt",
                generation_digest: "gen-1",
            },
        ))
        .unwrap();

        let after = SessionProjectionRegistry::project(&s).unwrap();
        assert_eq!(after.tool_cards, before.tool_cards);
        assert_eq!(after.total_usage, before.total_usage);
        assert!(after.active_surface_count < before.active_surface_count);
    }

    #[test]
    fn projection_clears_pending_hitl_calls_on_resumed_turn_and_completion() {
        let mut s = SessionLog::new("s-hitl-clear");
        s.append(
            SessionEventPayload::TurnStart { turn: 1 },
            1,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::ToolCall {
                turn: 1,
                step: 1,
                call_id: "c-hitl-1".into(),
                name: "bash".into(),
                raw_arguments: r#"{"command":"ls"}"#.into(),
            },
            2,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::ToolResult {
                turn: 1,
                step: 1,
                call_id: "c-hitl-1".into(),
                is_error: true,
                content: vec![ContentBlock::Text {
                    text: "Approval required".into(),
                }],
                error: Some(crate::agent::session::ToolErrorInfo {
                    name: "ApprovalRequired".into(),
                    code: "APPROVAL_REQUIRED".into(),
                    reason: Some("Approval required".into()),
                }),
                meta: None,
            },
            3,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::AwaitingHuman,
            },
            4,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

        let paused = SessionProjectionRegistry::project(&s).unwrap();
        assert_eq!(
            paused.last_turn_end_reason,
            Some(TurnEndReason::AwaitingHuman)
        );
        assert_eq!(paused.pending_hitl_calls, vec!["c-hitl-1".to_string()]);

        // Starting the resumed turn clears both stale last_turn_end_reason and pending_hitl_calls.
        s.append(
            SessionEventPayload::TurnStart { turn: 2 },
            5,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        let mid_resume = SessionProjectionRegistry::project(&s).unwrap();
        assert_eq!(mid_resume.last_turn_end_reason, None);
        assert!(mid_resume.pending_hitl_calls.is_empty());

        // Completing the resumed turn with a different call_id keeps pending_hitl_calls empty.
        s.append(
            SessionEventPayload::ToolCall {
                turn: 2,
                step: 1,
                call_id: "c-bash-approved".into(),
                name: "bash".into(),
                raw_arguments: r#"{"command":"ls"}"#.into(),
            },
            6,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::ToolResult {
                turn: 2,
                step: 1,
                call_id: "c-bash-approved".into(),
                is_error: false,
                content: vec![ContentBlock::Text { text: "ok".into() }],
                error: None,
                meta: None,
            },
            7,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        s.append(
            SessionEventPayload::TurnEnd {
                turn: 2,
                reason: TurnEndReason::Completed,
            },
            8,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

        let completed = SessionProjectionRegistry::project(&s).unwrap();
        assert_eq!(
            completed.last_turn_end_reason,
            Some(TurnEndReason::Completed)
        );
        assert!(completed.pending_hitl_calls.is_empty());
    }
}
