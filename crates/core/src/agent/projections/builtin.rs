//! Builtin incremental fold state and checkpoint serialization/restoration.

use std::collections::BTreeMap;

use crate::agent::session::{
    ContentBlock, EpochHeader, RequestContext, SessionEventEnvelope, SessionEventPayload,
    SessionLog, SessionSeq, SubagentCatalogEntry, SurfaceOp, TokenUsage, TurnEndReason,
};
use crate::agent::team_task_board::TeamTaskBoard;
use crate::agent::tool_pipeline::ToolCardView;
use crate::ports::{CoreError, CoreResult};

use super::inbox::{apply_inbox_event, SessionInboxSnapshot};
use super::types::{
    BuiltinProjectionCheckpoint, PtcDispatchProjection, ToolCardProjection, ToolCardStatus,
    BUILTIN_PROJECTION_STATE_VERSION,
};

#[derive(Debug, Clone)]
pub(super) struct BuiltinFoldState {
    pub(super) next_seq: SessionSeq,
    pub(super) inherited_event_count: u64,
    pub(super) active_surface_count: Option<usize>,
    pub(super) current_turn: u32,
    pub(super) active_header: Option<EpochHeader>,
    pub(super) active_context: Option<RequestContext>,
    pub(super) workspace_root: Option<String>,
    pub(super) total_usage: TokenUsage,
    pub(super) task_board: TeamTaskBoard,
    pub(super) subagent_catalog: Vec<SubagentCatalogEntry>,
    pub(super) cards: Vec<ToolCardProjection>,
    pub(super) card_index: BTreeMap<String, usize>,
    pub(super) inbox: SessionInboxSnapshot,
    pub(super) open_compaction: Option<String>,
    pub(super) last_turn_end_reason: Option<TurnEndReason>,
    pub(super) pending_hitl_calls: Vec<String>,
}

impl Default for BuiltinFoldState {
    fn default() -> Self {
        Self {
            next_seq: 0,
            inherited_event_count: 0,
            active_surface_count: Some(0),
            current_turn: 0,
            active_header: None,
            active_context: None,
            workspace_root: None,
            total_usage: TokenUsage::default(),
            task_board: TeamTaskBoard::default(),
            subagent_catalog: Vec::new(),
            cards: Vec::new(),
            card_index: BTreeMap::new(),
            inbox: SessionInboxSnapshot::default(),
            open_compaction: None,
            last_turn_end_reason: None,
            pending_hitl_calls: Vec::new(),
        }
    }
}

impl BuiltinFoldState {
    pub(super) fn advance(&mut self, session: &SessionLog) -> CoreResult<()> {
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
        self.active_surface_count = Some(session.surface().nodes().len());
        Ok(())
    }

    pub(super) fn advance_tail(
        &mut self,
        tail_events: &[SessionEventEnvelope],
    ) -> CoreResult<usize> {
        let mut applied = 0usize;
        for event in tail_events {
            if event.seq < self.next_seq {
                continue;
            }
            if event.seq != self.next_seq {
                return Err(CoreError::Checkpoint(format!(
                    "non-contiguous tail event seq {} (expected {})",
                    event.seq, self.next_seq
                )));
            }
            self.apply_one(event)?;
            self.next_seq += 1;
            applied += 1;
        }
        Ok(applied)
    }

    pub(super) fn to_checkpoint(&self) -> BuiltinProjectionCheckpoint {
        BuiltinProjectionCheckpoint {
            state_version: BUILTIN_PROJECTION_STATE_VERSION,
            next_seq: self.next_seq,
            active_surface_count: self.active_surface_count,
            current_turn: self.current_turn,
            active_header: self.active_header.clone(),
            active_context: self.active_context.clone(),
            workspace_root: self.workspace_root.clone(),
            total_usage: self.total_usage.clone(),
            task_board: self.task_board.clone(),
            subagent_catalog: self.subagent_catalog.clone(),
            cards: self.cards.clone(),
            inbox: self.inbox.clone(),
            open_compaction: self.open_compaction.clone(),
            last_turn_end_reason: self.last_turn_end_reason,
            pending_hitl_calls: self.pending_hitl_calls.clone(),
        }
    }

    pub(super) fn from_checkpoint(
        cp: &BuiltinProjectionCheckpoint,
        inherited_event_count: u64,
    ) -> CoreResult<Self> {
        if cp.state_version != BUILTIN_PROJECTION_STATE_VERSION {
            return Err(CoreError::Checkpoint(format!(
                "unsupported builtin projection state_version {} (expected {})",
                cp.state_version, BUILTIN_PROJECTION_STATE_VERSION
            )));
        }
        if cp.next_seq < inherited_event_count {
            return Err(CoreError::Checkpoint(format!(
                "builtin checkpoint next_seq {} precedes inherited_event_count {}",
                cp.next_seq, inherited_event_count
            )));
        }
        if cp.cards.len() as u64 > cp.next_seq {
            return Err(CoreError::Checkpoint(format!(
                "builtin checkpoint has {} tool cards for next_seq {}",
                cp.cards.len(),
                cp.next_seq
            )));
        }
        if cp.subagent_catalog.len() as u64 > cp.next_seq {
            return Err(CoreError::Checkpoint(format!(
                "builtin checkpoint has {} subagent entries for next_seq {}",
                cp.subagent_catalog.len(),
                cp.next_seq
            )));
        }
        let max_fork_tasks = cp.next_seq.saturating_sub(inherited_event_count);
        if cp.task_board.task_count() as u64 > max_fork_tasks {
            return Err(CoreError::Checkpoint(format!(
                "builtin checkpoint has {} team tasks for {} post-fork events (next_seq {}, inherited {})",
                cp.task_board.task_count(),
                max_fork_tasks,
                cp.next_seq,
                inherited_event_count
            )));
        }
        if cp.pending_hitl_calls.len() as u64 > cp.next_seq {
            return Err(CoreError::Checkpoint(format!(
                "builtin checkpoint has {} pending HITL calls for next_seq {}",
                cp.pending_hitl_calls.len(),
                cp.next_seq
            )));
        }
        if cp.open_compaction.is_some() && cp.next_seq == 0 {
            return Err(CoreError::Checkpoint(
                "builtin checkpoint has open_compaction at next_seq 0".into(),
            ));
        }
        if cp.workspace_root.is_some() && cp.next_seq == 0 {
            return Err(CoreError::Checkpoint(
                "builtin checkpoint has workspace_root at next_seq 0".into(),
            ));
        }
        if cp.active_context.is_some() && cp.next_seq == 0 {
            return Err(CoreError::Checkpoint(
                "builtin checkpoint has active_context at next_seq 0".into(),
            ));
        }
        if let Some(sc) = cp.active_surface_count {
            if sc as u64 > cp.next_seq {
                return Err(CoreError::Checkpoint(format!(
                    "builtin checkpoint has active_surface_count {sc} exceeding next_seq {}",
                    cp.next_seq
                )));
            }
        }
        if cp.next_seq == 0 && (!cp.inbox.next_turn.is_empty() || !cp.inbox.next_step.is_empty()) {
            return Err(CoreError::Checkpoint(
                "builtin checkpoint has queued inbox items at next_seq 0".into(),
            ));
        }
        cp.task_board
            .validate_invariants()
            .map_err(|e| CoreError::Checkpoint(e.to_string()))?;

        // Deterministically rebuild `card_index` from `cards`; later duplicates win
        // identically to `apply_one`.
        let mut card_index = BTreeMap::new();
        for (idx, card) in cp.cards.iter().enumerate() {
            card_index.insert(card.call_id.clone(), idx);
        }

        Ok(Self {
            next_seq: cp.next_seq,
            inherited_event_count,
            active_surface_count: cp.active_surface_count,
            current_turn: cp.current_turn,
            active_header: cp.active_header.clone(),
            active_context: cp.active_context.clone(),
            workspace_root: cp.workspace_root.clone(),
            total_usage: cp.total_usage.clone(),
            task_board: cp.task_board.clone(),
            subagent_catalog: cp.subagent_catalog.clone(),
            cards: cp.cards.clone(),
            card_index,
            inbox: cp.inbox.clone(),
            open_compaction: cp.open_compaction.clone(),
            last_turn_end_reason: cp.last_turn_end_reason,
            pending_hitl_calls: cp.pending_hitl_calls.clone(),
        })
    }

    fn apply_one(&mut self, event: &SessionEventEnvelope) -> CoreResult<()> {
        if let Some(ref mut surface_count) = self.active_surface_count {
            match (&event.payload, &event.surface_op) {
                (payload, Some(SurfaceOp::Append)) if payload.is_surface_event() => {
                    *surface_count = surface_count.saturating_add(1);
                }
                (payload, Some(SurfaceOp::Replace { shadowed_seqs, .. }))
                    if payload.is_surface_event() =>
                {
                    if shadowed_seqs.is_empty() || shadowed_seqs.len() > *surface_count {
                        return Err(CoreError::Checkpoint(format!(
                            "invalid surface replace span len {} for active_surface_count {} at seq {}",
                            shadowed_seqs.len(),
                            *surface_count,
                            event.seq
                        )));
                    }
                    *surface_count = *surface_count - shadowed_seqs.len() + 1;
                }
                (payload, None) if payload.is_surface_event() => {
                    return Err(CoreError::Checkpoint(format!(
                        "surface event at seq {} missing surface_op",
                        event.seq
                    )));
                }
                (payload, Some(_)) if !payload.is_surface_event() => {
                    return Err(CoreError::Checkpoint(format!(
                        "non-surface event at seq {} carries surface_op",
                        event.seq
                    )));
                }
                _ => {}
            }
        }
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
            SessionEventPayload::RequestContext {
                provider,
                model,
                context_window,
            } => {
                self.active_context = Some(RequestContext {
                    provider: provider.clone(),
                    model: model.clone(),
                    context_window: *context_window,
                });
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
            SessionEventPayload::WorkspaceRootChanged { workspace_root } => {
                let trimmed = workspace_root.trim();
                if !trimmed.is_empty() {
                    self.workspace_root = Some(trimmed.to_string());
                }
            }
            _ => {}
        }
        Ok(())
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
