//! Existing projection regression tests (compaction preservation and HITL clearing).

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;

use super::*;
use crate::agent::compaction::{
    compact_balanced_region, CompactionRequest, CompactionSummarizerPort,
};
use crate::agent::session::{
    ContentBlock, EpochHeader, HeaderReason, MessageSource, SessionEventEnvelope,
    SessionEventPayload, SessionLog, SessionPersistencePort, SurfaceOp, TokenUsage, ToolCallSpec,
    TurnEndReason,
};
use crate::agent::tool_pipeline::ToolCardView;
use crate::ports::CoreResult;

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
        &crate::agent::compaction_seam::CharEstimateTokenMeter,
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
                effect: None,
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

#[test]
fn ptc_dispatch_attaches_to_tool_card_and_workspace_root_roundtrips_checkpoint() {
    let mut s = SessionLog::new("s-ptc-ws");
    s.append(
        SessionEventPayload::WorkspaceRootChanged {
            workspace_root: "/ws/alpha".into(),
        },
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
            call_id: "call-ptc-42".into(),
            name: "run_code".into(),
            raw_arguments: r#"{"code":"1+1"}"#.into(),
        },
        2,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    s.append(
        SessionEventPayload::ToolPtcDispatch {
            parent_call_id: "call-ptc-42".into(),
            sub_call_id: "sub-1".into(),
            name: "grep".into(),
            is_error: false,
            content: vec![ContentBlock::Text {
                text: "match line 1".into(),
            }],
        },
        3,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();

    let mut reg = SessionProjectionRegistry::new();
    let snap = reg.snapshot(&s).unwrap();
    assert_eq!(snap.workspace_root.as_deref(), Some("/ws/alpha"));
    assert_eq!(snap.tool_cards.len(), 1);
    assert_eq!(snap.tool_cards[0].call_id, "call-ptc-42");
    assert_eq!(snap.tool_cards[0].ptc_dispatches.len(), 1);
    assert_eq!(snap.tool_cards[0].ptc_dispatches[0].sub_call_id, "sub-1");
    assert_eq!(snap.tool_cards[0].ptc_dispatches[0].name, "grep");
    assert_eq!(snap.tool_cards[0].ptc_dispatches[0].preview, "match line 1");

    let cp = reg.checkpoint(&s).unwrap();
    let mut restored_reg = SessionProjectionRegistry::new();
    restored_reg.restore_from_checkpoint(&cp).unwrap();
    let restored_snap = restored_reg.snapshot(&s).unwrap();
    assert_eq!(restored_snap, snap);

    // Tampered checkpoint with workspace_root at next_seq == 0 must be rejected.
    let mut bad_cp = cp;
    if let Some(b) = bad_cp.builtin.as_mut() {
        b.next_seq = 0;
        b.cards.clear();
        b.workspace_root = Some("/ws/tampered".into());
    }
    let mut reject_reg = SessionProjectionRegistry::new();
    assert!(reject_reg.restore_from_checkpoint(&bad_cp).is_err());
}
