//! Unit tests for `SessionProjectionRegistry::snapshot_tail`, `cached_restore_floor`,
//! `checkpoint_cached`, truncation detection, legacy checkpoint fallback, and
//! `claim_session_step_batch` `SubagentSettled` coalescing.

use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::agent::session::{
    ContentBlock, EpochHeader, HeaderReason, InboxTarget, MessageSource, QueuedInput,
    RequestContext, SessionEventEnvelope, SessionEventPayload, SessionLog, SubagentCatalogEntry,
    SurfaceOp, TeamTaskSnapshot, TeamTaskStatus, TokenUsage, ToolCallSpec, TurnEndReason,
};

struct EventCountUnit;
impl ProjectionUnit for EventCountUnit {
    fn key(&self) -> &str {
        "custom_count"
    }
    fn state_version(&self) -> u32 {
        1
    }
    fn init(&self, _session_id: &str, _inherited_event_count: u64) -> Value {
        json!({ "seen": 0u64 })
    }
    fn apply_event(&self, mut state: Value, event: &SessionEventEnvelope) -> Value {
        let prev = state["seen"].as_u64().unwrap_or(0);
        state["seen"] = json!(prev + 1);
        state["last"] = json!(event.seq);
        state
    }
}

fn build_compacted_and_rich_session() -> SessionLog {
    let mut s = SessionLog::new("s-tail-rich");
    let mut ts = 10u64;
    let mut push = |payload: SessionEventPayload, op: Option<SurfaceOp>| {
        ts += 1;
        s.append(payload, ts, op, vec![], "g1", false).unwrap().seq
    };

    let sys_seq = push(
        SessionEventPayload::SystemMessage {
            turn: 0,
            step: 0,
            content: vec![ContentBlock::Text { text: "sys".into() }],
            source_id: "preset".into(),
            reset: false,
        },
        Some(SurfaceOp::Append),
    );
    assert_eq!(sys_seq, 0);
    push(SessionEventPayload::TurnStart { turn: 1 }, None);
    push(
        SessionEventPayload::RequestHeader {
            header: EpochHeader {
                provider: "openai".into(),
                model: "gpt-4o".into(),
                reasoning_effort: None,
                max_tokens: Some(4096),
                tool_names: vec!["read".into()],
            },
            reason: HeaderReason::Initial,
            starts_series: true,
        },
        None,
    );
    push(
        SessionEventPayload::RequestContext {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            context_window: Some(128_000),
        },
        None,
    );
    push(
        SessionEventPayload::WorkspaceRootChanged {
            workspace_root: "/tmp/ws-a".into(),
        },
        None,
    );
    let u1 = push(
        SessionEventPayload::UserMessage {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text { text: "hi".into() }],
            source: MessageSource::User,
        },
        Some(SurfaceOp::Append),
    );
    let a1 = push(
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
                prompt_tokens: 100,
                completion_tokens: 20,
                cached_tokens: 10,
                cache_write_tokens: 0,
            }),
            interrupted: false,
        },
        Some(SurfaceOp::Append),
    );
    push(
        SessionEventPayload::ToolCall {
            turn: 1,
            step: 1,
            call_id: "c1".into(),
            name: "read".into(),
            raw_arguments: "{}".into(),
        },
        None,
    );
    let tr1 = push(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "c1".into(),
            is_error: false,
            content: vec![ContentBlock::Text {
                text: "content".into(),
            }],
            error: None,
            meta: None,
        },
        Some(SurfaceOp::Append),
    );
    // Stage-1 replacement on tr1 (replaces 1 node with 1 node).
    let tr1_rep = push(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "c1".into(),
            is_error: false,
            content: vec![ContentBlock::SpillPreview {
                spill_id: "sp-1".into(),
                preview: "head".into(),
                total_lines: 10,
                total_bytes: 500,
            }],
            error: None,
            meta: None,
        },
        Some(SurfaceOp::Replace {
            start_seq: tr1,
            end_seq: tr1,
            shadowed_seqs: vec![tr1],
        }),
    );
    push(
        SessionEventPayload::SubagentCatalogAdded {
            entry: SubagentCatalogEntry {
                child_session_id: "sub-1".into(),
                parent_session_id: "s-tail-rich".into(),
                name: "lead/w1".into(),
                mode: "spawn".into(),
                label: "worker".into(),
            },
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: TeamTaskSnapshot {
                id: "t1".into(),
                revision: 1,
                subject: "build".into(),
                description: "desc".into(),
                status: TeamTaskStatus::Pending,
                owner_id: None,
                owner_name: None,
                blocked_by: vec![],
                write_scopes: vec!["src/".into()],
            },
        },
        None,
    );
    // Stage-2 compaction replacing [u1, a1, tr1_rep] (3 nodes -> 1 node).
    push(
        SessionEventPayload::CompactionStart {
            compaction_id: "cmp-1".into(),
            turn: Some(1),
        },
        None,
    );
    push(
        SessionEventPayload::UserMessage {
            message_id: "compact-cmp-1".into(),
            content: vec![ContentBlock::Text {
                text: "summary".into(),
            }],
            source: MessageSource::CompactionCheckpoint {
                compaction_id: "cmp-1".into(),
            },
        },
        Some(SurfaceOp::Replace {
            start_seq: u1,
            end_seq: tr1_rep,
            shadowed_seqs: vec![u1, a1, tr1_rep],
        }),
    );
    push(
        SessionEventPayload::CompactionEnd {
            compaction_id: "cmp-1".into(),
            turn: Some(1),
            error: None,
        },
        None,
    );
    push(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        None,
    );
    s
}

#[test]
fn snapshot_tail_matches_full_replay_at_every_cut_boundary() {
    let full = build_compacted_and_rich_session();
    let all_events = full.events();
    let total = all_events.len();

    let mut truth_reg = SessionProjectionRegistry::new();
    truth_reg.register_unit(Arc::new(EventCountUnit)).unwrap();
    let expected = truth_reg.snapshot(&full).unwrap();
    assert_eq!(
        expected.active_context,
        Some(RequestContext {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            context_window: Some(128_000),
        })
    );

    for cut in 1..=total {
        let prefix_log = SessionLog::from_events(full.id(), all_events[..cut].to_vec(), 0).unwrap();
        let mut writer_reg = SessionProjectionRegistry::new();
        writer_reg.register_unit(Arc::new(EventCountUnit)).unwrap();
        let cp = writer_reg.checkpoint(&prefix_log).unwrap();

        let mut reader_reg = SessionProjectionRegistry::new();
        reader_reg.register_unit(Arc::new(EventCountUnit)).unwrap();
        reader_reg.restore_from_checkpoint(&cp).unwrap();
        let floor = reader_reg
            .cached_restore_floor(full.id(), full.inherited_event_count())
            .expect("checkpoint with active_surface_count must yield floor");
        let tail = &all_events[floor as usize..];
        let snap = reader_reg
            .snapshot_tail(full.id(), full.inherited_event_count(), floor, tail)
            .unwrap();
        assert_eq!(snap, expected, "mismatch at cut boundary {cut}");
        let cached_cp = reader_reg.checkpoint_cached(full.id()).unwrap();
        assert_eq!(cached_cp.next_seq(), total as u64);
    }
}

#[test]
fn snapshot_tail_detects_truncation_and_legacy_checkpoint_and_clears_cache() {
    let full = build_compacted_and_rich_session();
    let mut writer = SessionProjectionRegistry::new();
    let mut cp = writer.checkpoint(&full).unwrap();

    // Truncation: empty tail slice for non-empty checkpoint must fail closed.
    let mut reg = SessionProjectionRegistry::new();
    reg.restore_from_checkpoint(&cp).unwrap();
    let floor = reg.cached_restore_floor(full.id(), 0).unwrap();
    assert!(reg.snapshot_tail(full.id(), 0, floor, &[]).is_err());
    assert!(
        reg.cached_restore_floor(full.id(), 0).is_none(),
        "failed snapshot_tail must clear session cache"
    );

    // Legacy checkpoint without active_surface_count forces full replay (floor == None).
    cp.builtin.as_mut().unwrap().active_surface_count = None;
    reg.restore_from_checkpoint(&cp).unwrap();
    assert!(reg.cached_restore_floor(full.id(), 0).is_none());
}

#[test]
fn claim_session_step_batch_coalesces_leading_subagent_settled_with_next_user_input() {
    let mut session = SessionLog::new("s-inbox-sub");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "sub-1-settled".into(),
            content: vec![ContentBlock::Text {
                text: "child 1 done".into(),
            }],
            source: MessageSource::SubagentSettled {
                sender_session_id: "sub-1".into(),
                summary: "child 1 done".into(),
                stop_reason: "completed".into(),
            },
        },
        1,
    )
    .unwrap();
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "sub-2-settled".into(),
            content: vec![ContentBlock::Text {
                text: "child 2 done".into(),
            }],
            source: MessageSource::SubagentSettled {
                sender_session_id: "sub-2".into(),
                summary: "child 2 done".into(),
                stop_reason: "completed".into(),
            },
        },
        2,
    )
    .unwrap();
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "user-1".into(),
            content: vec![ContentBlock::Text {
                text: "what did they find?".into(),
            }],
            source: MessageSource::User,
        },
        3,
    )
    .unwrap();
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "user-2".into(),
            content: vec![ContentBlock::Text {
                text: "next queued prompt".into(),
            }],
            source: MessageSource::User,
        },
        4,
    )
    .unwrap();

    let batch = claim_session_step_batch(&mut session, true, 5).unwrap();
    let ids: Vec<&str> = batch.iter().map(|i| i.message_id.as_str()).collect();
    assert_eq!(ids, vec!["sub-1-settled", "sub-2-settled", "user-1"]);

    let remaining = fold_session_inbox(&session).unwrap();
    assert_eq!(remaining.next_turn.len(), 1);
    assert_eq!(remaining.next_turn[0].message_id, "user-2");
}

#[test]
fn paused_children_do_not_take_the_next_user_turn() {
    let mut session = SessionLog::new("parent");
    let notice = |producer: &str| MessageSource::Injected {
        producer: producer.into(),
    };
    for (id, source) in [
        ("sub-pause-v1:child-a", notice("runtime-subagent")),
        ("sub-pause-v1:child-b", notice("runtime-subagent")),
        ("op-new", MessageSource::User),
        ("sub-pause-v1:untrusted", notice("another-producer")),
        ("other-notice", notice("runtime-subagent")),
        ("op-later", MessageSource::User),
    ] {
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: id.into(),
                source,
                content: vec![],
            },
            1,
        )
        .unwrap();
    }
    for expected in [
        vec!["sub-pause-v1:child-a", "sub-pause-v1:child-b", "op-new"],
        vec!["sub-pause-v1:untrusted"],
        vec!["other-notice"],
        vec!["op-later"],
    ] {
        let batch = claim_session_step_batch(&mut session, true, 2).unwrap();
        assert_eq!(
            batch
                .iter()
                .map(|v| v.message_id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
    assert!(fold_session_inbox(&session).unwrap().next_turn.is_empty());
}
