//! SessionProjectionRegistry: deterministic fold of SessionLog events into
//! UI/client state snapshots (task board, usage, header, subagents, tool cards, inbox)
//! alongside the transient AssistantStreamFrame (ADR-0018).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agent::compaction::open_compaction;
use crate::agent::session::{
    CompactStreamFrame, ContentBlock, EpochHeader, InboxTarget, QueuedInput, SessionEventPayload,
    SessionLog, SubagentCatalogEntry, TeamTaskSnapshot, TokenUsage, TurnEndReason,
};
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
    pub subagent_catalog: Vec<SubagentCatalogEntry>,
    pub tool_cards: Vec<ToolCardProjection>,
    pub pending_inbox_next_turn: usize,
    pub pending_inbox_next_step: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_compaction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn_end_reason: Option<TurnEndReason>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionInboxSnapshot {
    pub next_turn: Vec<QueuedInput>,
    pub next_step: Vec<QueuedInput>,
}

pub fn fold_session_inbox(session: &SessionLog) -> CoreResult<SessionInboxSnapshot> {
    let mut snap = SessionInboxSnapshot::default();
    for event in session.events() {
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
    }
    Ok(snap)
}

pub fn enqueue_session_input(
    session: &mut SessionLog,
    target: InboxTarget,
    input: QueuedInput,
    timestamp_ms: u64,
) -> CoreResult<()> {
    let snap = fold_session_inbox(session)?;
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
        let len = snap.next_turn.len();
        batch.extend(snap.next_turn);
        session.append(
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextTurn,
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

#[derive(Debug, Default)]
pub struct SessionProjectionRegistry;

impl SessionProjectionRegistry {
    pub fn project(session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let mut current_turn = 0u32;
        let mut active_header = None;
        let mut total_usage = TokenUsage::default();
        let mut tasks_by_id: BTreeMap<String, TeamTaskSnapshot> = BTreeMap::new();
        let mut subagent_catalog = Vec::new();
        let mut cards: Vec<ToolCardProjection> = Vec::new();
        let mut card_index: BTreeMap<String, usize> = BTreeMap::new();
        let mut last_turn_end_reason = None;

        for event in session.events() {
            match &event.payload {
                SessionEventPayload::TurnStart { turn } => current_turn = (*turn).max(current_turn),
                SessionEventPayload::TurnEnd { reason, .. } => {
                    last_turn_end_reason = Some(*reason);
                }
                SessionEventPayload::RequestHeader { header, .. } => {
                    active_header = Some(header.clone());
                }
                SessionEventPayload::AssistantMessage { usage: Some(u), .. }
                | SessionEventPayload::AssistantAttempt { usage: Some(u), .. } => {
                    total_usage.prompt_tokens =
                        total_usage.prompt_tokens.saturating_add(u.prompt_tokens);
                    total_usage.completion_tokens = total_usage
                        .completion_tokens
                        .saturating_add(u.completion_tokens);
                    total_usage.cached_tokens =
                        total_usage.cached_tokens.saturating_add(u.cached_tokens);
                }
                SessionEventPayload::ToolCall {
                    turn,
                    step,
                    call_id,
                    name,
                    ..
                } => {
                    let idx = cards.len();
                    card_index.insert(call_id.clone(), idx);
                    cards.push(ToolCardProjection {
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
                    meta,
                    ..
                } => {
                    if let Some(&idx) = card_index.get(call_id) {
                        cards[idx].is_error = *is_error;
                        cards[idx].status = if *is_error {
                            ToolCardStatus::Failed
                        } else {
                            ToolCardStatus::Succeeded
                        };
                        if let Some(m) = meta {
                            if let Ok(view) = serde_json::from_value::<ToolCardView>(m.clone()) {
                                cards[idx].view = Some(view);
                            }
                        }
                    }
                }
                SessionEventPayload::ToolPtcDispatch {
                    parent_call_id,
                    sub_call_id,
                    name,
                    is_error,
                    content,
                } => {
                    if let Some(&idx) = card_index.get(parent_call_id) {
                        let preview = first_block_preview(content);
                        cards[idx].ptc_dispatches.push(PtcDispatchProjection {
                            sub_call_id: sub_call_id.clone(),
                            name: name.clone(),
                            is_error: *is_error,
                            preview,
                        });
                    }
                }
                SessionEventPayload::SubagentCatalogAdded { entry } => {
                    subagent_catalog.push(entry.clone());
                }
                SessionEventPayload::TeamTaskUpdated { snapshot } => {
                    tasks_by_id.insert(snapshot.id.clone(), snapshot.clone());
                }
                _ => {}
            }
        }

        let inbox = fold_session_inbox(session)?;
        Ok(SessionProjectionsSnapshot {
            session_id: session.id().to_string(),
            event_count: session.events().len(),
            active_surface_count: session.surface().nodes().len(),
            current_turn,
            active_header,
            total_usage,
            team_tasks: tasks_by_id.into_values().collect(),
            subagent_catalog,
            tool_cards: cards,
            pending_inbox_next_turn: inbox.next_turn.len(),
            pending_inbox_next_step: inbox.next_step.len(),
            interrupted_compaction: open_compaction(session).map(str::to_owned),
            last_turn_end_reason,
        })
    }
}

fn first_block_preview(blocks: &[ContentBlock]) -> String {
    match blocks.first() {
        Some(ContentBlock::Text { text }) => text.chars().take(120).collect(),
        Some(ContentBlock::SpillPreview { preview, .. }) => preview.chars().take(120).collect(),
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
}
