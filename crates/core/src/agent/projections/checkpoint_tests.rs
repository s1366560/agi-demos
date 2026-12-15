//! Unit tests for persistent `ProjectionCheckpoint` serialization, incremental
//! restoration, custom `ProjectionUnit` versioning, fork isolation, and
//! fail-closed corrupt checkpoint rejection.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::agent::session::{
    ContentBlock, EpochHeader, HeaderReason, InboxTarget, MessageSource, QueuedInput,
    SessionEventEnvelope, SessionEventPayload, SessionLog, SubagentCatalogEntry, SurfaceOp,
    TeamTaskSnapshot, TeamTaskStatus, TokenUsage, ToolCallSpec, ToolErrorInfo, TurnEndReason,
};
use crate::agent::tool_pipeline::ToolCardView;
use crate::ports::CoreError;

struct CountingUnit {
    key: String,
    version: u32,
    apply_calls: Arc<AtomicUsize>,
}

impl CountingUnit {
    fn new(key: &str, version: u32) -> (Arc<Self>, Arc<AtomicUsize>) {
        let counter = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                key: key.to_string(),
                version,
                apply_calls: Arc::clone(&counter),
            }),
            counter,
        )
    }
}

impl ProjectionUnit for CountingUnit {
    fn key(&self) -> &str {
        &self.key
    }

    fn state_version(&self) -> u32 {
        self.version
    }

    fn init(&self, session_id: &str, inherited_event_count: u64) -> Value {
        json!({
            "session_id": session_id,
            "inherited": inherited_event_count,
            "count": 0u64,
            "last_seq": null,
        })
    }

    fn apply_event(&self, mut state: Value, event: &SessionEventEnvelope) -> Value {
        self.apply_calls.fetch_add(1, Ordering::SeqCst);
        let prev = state["count"].as_u64().unwrap_or(0);
        state["count"] = json!(prev + 1);
        state["last_seq"] = json!(event.seq);
        state
    }
}

fn task_snap(
    id: &str,
    rev: u64,
    status: TeamTaskStatus,
    blocked_by: Vec<&str>,
    scopes: Vec<&str>,
) -> TeamTaskSnapshot {
    TeamTaskSnapshot {
        id: id.into(),
        revision: rev,
        subject: format!("Task {id}"),
        description: format!("Desc {id}"),
        status,
        owner_id: Some("agent-1".into()),
        owner_name: Some("Worker".into()),
        blocked_by: blocked_by.into_iter().map(str::to_string).collect(),
        write_scopes: scopes.into_iter().map(str::to_string).collect(),
    }
}

fn build_rich_session() -> SessionLog {
    let mut s = SessionLog::new("s-rich");
    let mut ts = 100u64;
    let mut push = |payload: SessionEventPayload, op: Option<SurfaceOp>| {
        ts += 1;
        s.append(payload, ts, op, vec![], "", false).unwrap().seq
    };

    push(SessionEventPayload::TurnStart { turn: 1 }, None);
    push(
        SessionEventPayload::RequestHeader {
            header: EpochHeader {
                provider: "anthropic".into(),
                model: "claude-sonnet".into(),
                reasoning_effort: Some("high".into()),
                max_tokens: Some(4096),
                tool_names: vec!["read".into(), "run_code".into()],
            },
            reason: HeaderReason::Initial,
            starts_series: true,
        },
        None,
    );
    push(
        SessionEventPayload::UserMessage {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "analyze repo".into(),
            }],
            source: MessageSource::User,
        },
        Some(SurfaceOp::Append),
    );
    push(
        SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![ContentBlock::Thinking {
                text: "planning".into(),
                signature: Some("sig-1".into()),
                redacted: false,
            }],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-ptc".into(),
                name: "run_code".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![],
            usage: Some(TokenUsage {
                prompt_tokens: 120,
                completion_tokens: 45,
                cached_tokens: 30,
                cache_write_tokens: 10,
            }),
            interrupted: false,
        },
        Some(SurfaceOp::Append),
    );
    push(
        SessionEventPayload::ToolCall {
            turn: 1,
            step: 1,
            call_id: "c-ptc".into(),
            name: "run_code".into(),
            raw_arguments: "{}".into(),
        },
        None,
    );
    push(
        SessionEventPayload::ToolPtcDispatch {
            parent_call_id: "c-ptc".into(),
            sub_call_id: "sub-1".into(),
            name: "read".into(),
            is_error: false,
            content: vec![ContentBlock::Text {
                text: "file body".into(),
            }],
        },
        None,
    );
    let tr_seq = push(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "c-ptc".into(),
            is_error: false,
            content: vec![ContentBlock::Text { text: "ok".into() }],
            error: None,
            meta: Some(
                serde_json::to_value(ToolCardView::Generic {
                    title: "run_code".into(),
                    summary: Some("1 dispatch".into()),
                })
                .unwrap(),
            ),
        },
        Some(SurfaceOp::Append),
    );
    // Stage-1 spill SurfaceOp::Replace
    push(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "c-ptc".into(),
            is_error: false,
            content: vec![ContentBlock::SpillPreview {
                spill_id: "sp-1".into(),
                preview: "ok".into(),
                total_lines: 1,
                total_bytes: 2,
            }],
            error: None,
            meta: None,
        },
        Some(SurfaceOp::Replace {
            start_seq: tr_seq,
            end_seq: tr_seq,
            shadowed_seqs: vec![tr_seq],
        }),
    );
    // Subagent + TeamTask DAG + write-scope warning + Deleted tombstone
    push(
        SessionEventPayload::SubagentCatalogAdded {
            entry: SubagentCatalogEntry {
                child_session_id: "sub-sess-1".into(),
                parent_session_id: "s-rich".into(),
                name: "explorer".into(),
                mode: "fork".into(),
                label: "Audit".into(),
            },
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap("t1", 1, TeamTaskStatus::Pending, vec![], vec!["src/a.rs"]),
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap("t2", 1, TeamTaskStatus::Pending, vec![], vec!["src/a.rs"]),
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap(
                "t1",
                2,
                TeamTaskStatus::InProgress,
                vec![],
                vec!["src/a.rs"],
            ),
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap("t1", 3, TeamTaskStatus::Completed, vec![], vec!["src/a.rs"]),
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap(
                "t3",
                1,
                TeamTaskStatus::Pending,
                vec!["t1"],
                vec!["src/b.rs"],
            ),
        },
        None,
    );
    push(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap(
                "t3",
                2,
                TeamTaskStatus::Deleted,
                vec!["t1"],
                vec!["src/b.rs"],
            ),
        },
        None,
    );
    // Inbox enqueue & claim + HITL pause spanning turns
    push(
        SessionEventPayload::InboxSpliced {
            target: InboxTarget::NextStep,
            start: 0,
            delete_count: 0,
            inserted: vec![QueuedInput {
                message_id: "q1".into(),
                content: vec![ContentBlock::Text {
                    text: "steer me".into(),
                }],
                source: MessageSource::User,
            }],
        },
        None,
    );
    push(
        SessionEventPayload::ToolCall {
            turn: 1,
            step: 2,
            call_id: "c-hitl".into(),
            name: "bash".into(),
            raw_arguments: "{}".into(),
        },
        None,
    );
    push(
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 2,
            call_id: "c-hitl".into(),
            is_error: true,
            content: vec![ContentBlock::Text {
                text: "need approval".into(),
            }],
            error: Some(ToolErrorInfo {
                effect: None,
                name: "ApprovalRequired".into(),
                code: "APPROVAL_REQUIRED".into(),
                reason: Some("approval".into()),
            }),
            meta: None,
        },
        Some(SurfaceOp::Append),
    );
    push(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::AwaitingHuman,
        },
        None,
    );
    // Compaction start -> end spanning boundary + next turn clearing HITL + inbox claim
    push(
        SessionEventPayload::CompactionStart {
            compaction_id: "cmp-9".into(),
            turn: Some(1),
        },
        None,
    );
    push(
        SessionEventPayload::CompactionEnd {
            compaction_id: "cmp-9".into(),
            turn: Some(1),
            error: None,
        },
        None,
    );
    push(SessionEventPayload::TurnStart { turn: 2 }, None);
    push(
        SessionEventPayload::InboxSpliced {
            target: InboxTarget::NextStep,
            start: 0,
            delete_count: 1,
            inserted: vec![],
        },
        None,
    );
    push(
        SessionEventPayload::TurnEnd {
            turn: 2,
            reason: TurnEndReason::Completed,
        },
        None,
    );
    s
}

#[test]
fn checkpoint_restore_matches_full_replay_at_every_cut_boundary() {
    let full = build_rich_session();
    let total = full.events().len();
    let expected = SessionProjectionRegistry::project(&full).unwrap();

    for cut in 0..=total {
        let prefix = SessionLog::from_events("s-rich", full.events()[..cut].to_vec(), 0).unwrap();
        let mut producer = SessionProjectionRegistry::new();
        let cp = producer.checkpoint(&prefix).unwrap();
        assert_eq!(cp.schema_version, PROJECTION_CHECKPOINT_SCHEMA_VERSION);
        assert_eq!(cp.next_seq(), cut as u64);
        assert_eq!(cp.last_seq(), (cut as u64).checked_sub(1));

        let raw = serde_json::to_string(&cp).unwrap();
        let decoded: ProjectionCheckpoint = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded, cp);

        let mut consumer = SessionProjectionRegistry::new();
        consumer.restore_from_checkpoint(&decoded).unwrap();
        let actual = consumer.snapshot(&full).unwrap();
        assert_eq!(
            actual, expected,
            "checkpoint/restore mismatch at cut boundary K={cut}/{total}"
        );
    }
}

#[test]
fn incremental_restore_folds_only_tail_and_handles_unit_registration_and_version_bump() {
    let full = build_rich_session();
    let total = full.events().len();
    let cut = total / 2;
    let prefix = SessionLog::from_events("s-rich", full.events()[..cut].to_vec(), 0).unwrap();

    let (unit_x_v1, x_prod_calls) = CountingUnit::new("unit.x", 1);
    let (unit_z_v1, _) = CountingUnit::new("unit.z", 1);
    let mut prod = SessionProjectionRegistry::new();
    prod.register_unit(unit_x_v1).unwrap();
    prod.register_unit(unit_z_v1).unwrap();
    let cp = prod.checkpoint(&prefix).unwrap();
    assert_eq!(x_prod_calls.load(Ordering::SeqCst), cut);

    // 1. Register X before restore + new unit Y absent from checkpoint; Z omitted.
    let (unit_x_cons, x_calls) = CountingUnit::new("unit.x", 1);
    let (unit_y_cons, y_calls) = CountingUnit::new("unit.y", 1);
    let mut cons = SessionProjectionRegistry::new();
    cons.register_unit(unit_x_cons).unwrap();
    cons.register_unit(unit_y_cons).unwrap();
    assert_eq!(cons.restore_floor(&cp), 0); // unit.y missing from checkpoint
    cons.restore_from_checkpoint(&cp).unwrap();
    let snap = cons.snapshot(&full).unwrap();
    assert_eq!(x_calls.load(Ordering::SeqCst), total - cut);
    assert_eq!(y_calls.load(Ordering::SeqCst), total);
    assert_eq!(snap.custom_views["unit.x"]["count"], json!(total as u64));
    assert_eq!(snap.custom_views["unit.y"]["count"], json!(total as u64));
    assert!(!snap.custom_views.contains_key("unit.z"));

    // 2. Register X AFTER restore_from_checkpoint -> still replays strictly tail.
    let (unit_x_late, x_late_calls) = CountingUnit::new("unit.x", 1);
    let mut late = SessionProjectionRegistry::new();
    late.restore_from_checkpoint(&cp).unwrap();
    late.register_unit(unit_x_late).unwrap();
    let snap_late = late.snapshot(&full).unwrap();
    assert_eq!(x_late_calls.load(Ordering::SeqCst), total - cut);
    assert_eq!(
        snap_late.custom_views["unit.x"]["count"],
        json!(total as u64)
    );

    // 3. Version bump on unit.x (v1 -> v2) forces full replay from 0 and restore_floor == 0.
    let (unit_x_v2, x_v2_calls) = CountingUnit::new("unit.x", 2);
    let mut bumped = SessionProjectionRegistry::new();
    bumped.register_unit(unit_x_v2).unwrap();
    assert_eq!(bumped.restore_floor(&cp), 0);
    bumped.restore_from_checkpoint(&cp).unwrap();
    let snap_v2 = bumped.snapshot(&full).unwrap();
    assert_eq!(x_v2_calls.load(Ordering::SeqCst), total);
    assert_eq!(snap_v2.custom_views["unit.x"]["count"], json!(total as u64));
}

#[test]
fn forked_session_checkpoint_preserves_inherited_isolation_and_chained_deletes() {
    let mut parent = SessionLog::new("parent");
    parent
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("p-task", 1, TeamTaskStatus::Pending, vec![], vec!["p.rs"]),
            },
            10,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    parent
        .append(
            SessionEventPayload::TurnStart { turn: 1 },
            11,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    parent
        .append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Completed,
            },
            12,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

    let mut child = parent.fork("child", Some(2), 20).unwrap();
    assert!(child.inherited_event_count() > 0);
    // Child creates B, then A blocked by B, then deletes A, then deletes B (valid chained delete!).
    child
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("b", 1, TeamTaskStatus::Pending, vec![], vec![]),
            },
            21,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    child
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("a", 1, TeamTaskStatus::Pending, vec!["b"], vec![]),
            },
            22,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    child
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("a", 2, TeamTaskStatus::Deleted, vec!["b"], vec![]),
            },
            23,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();
    child
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("b", 2, TeamTaskStatus::Deleted, vec![], vec![]),
            },
            24,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

    let mut prod = SessionProjectionRegistry::new();
    let cp = prod.checkpoint(&child).unwrap();
    assert_eq!(cp.inherited_event_count, child.inherited_event_count());

    // Append another task after checkpointing.
    child
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: task_snap("c", 1, TeamTaskStatus::Pending, vec![], vec!["c.rs"]),
            },
            25,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

    let mut cons = SessionProjectionRegistry::new();
    cons.restore_from_checkpoint(&cp).unwrap();
    let actual = cons.snapshot(&child).unwrap();
    let expected = SessionProjectionRegistry::project(&child).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(actual.team_tasks.len(), 1);
    assert_eq!(actual.team_tasks[0].id, "c");

    // Deleted tombstone 'b' must still block re-creation at revision 1.
    let mut bad = child.clone();
    bad.append(
        SessionEventPayload::TeamTaskUpdated {
            snapshot: task_snap("b", 1, TeamTaskStatus::Pending, vec![], vec![]),
        },
        26,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    assert!(cons.snapshot(&bad).is_err());
}

#[test]
fn restore_floor_accounts_for_builtin_and_all_registered_units() {
    let empty = SessionLog::new("s-floor");
    let mut reg = SessionProjectionRegistry::new();
    let empty_cp = reg.checkpoint(&empty).unwrap();
    assert_eq!(reg.restore_floor(&empty_cp), 0);

    let full = build_rich_session();
    let total = full.next_seq();
    let cp_no_units = reg.checkpoint(&full).unwrap();
    assert_eq!(reg.restore_floor(&cp_no_units), total - 1);

    let (u1, _) = CountingUnit::new("u1", 1);
    reg.register_unit(u1).unwrap();
    // Registered unit missing from checkpoint -> floor 0.
    assert_eq!(reg.restore_floor(&cp_no_units), 0);

    let mut cp_with_u1 = reg.checkpoint(&full).unwrap();
    assert_eq!(reg.restore_floor(&cp_with_u1), total - 1);

    // Lower unit watermark pulls floor down.
    cp_with_u1.rows.get_mut("u1").unwrap().as_of_seq = 4;
    assert_eq!(reg.restore_floor(&cp_with_u1), 4);

    // Wrong schema_version or missing builtin -> 0.
    let mut bad_ver = cp_with_u1.clone();
    bad_ver.schema_version = 99;
    assert_eq!(reg.restore_floor(&bad_ver), 0);

    let mut no_builtin = cp_with_u1;
    no_builtin.builtin = None;
    assert_eq!(reg.restore_floor(&no_builtin), 0);
}

#[test]
fn corrupt_checkpoints_fail_closed_atomically_and_truncation_recovers_cleanly() {
    let full = build_rich_session();
    let mut reg = SessionProjectionRegistry::new();
    let valid_cp = reg.checkpoint(&full).unwrap();
    let baseline = reg.snapshot(&full).unwrap();

    let mut cases: Vec<ProjectionCheckpoint> = Vec::new();
    // 1. Bad schema_version
    let mut c = valid_cp.clone();
    c.schema_version = 99;
    cases.push(c);
    // 2. Bad builtin state_version
    let mut c = valid_cp.clone();
    c.builtin.as_mut().unwrap().state_version = 77;
    cases.push(c);
    // 3. Empty session_id
    let mut c = valid_cp.clone();
    c.session_id = "   ".into();
    cases.push(c);
    // 4. u64::MAX row as_of_seq overflow
    let mut c = valid_cp.clone();
    c.rows.insert(
        "overflow".into(),
        ProjectionCheckpointRow {
            state_version: 1,
            as_of_seq: u64::MAX,
            state: Value::Null,
        },
    );
    cases.push(c);
    // 5. Impossible cards.len() > next_seq
    let mut c = valid_cp.clone();
    c.builtin.as_mut().unwrap().next_seq = 1;
    cases.push(c);
    // 6. next_seq < inherited_event_count
    let mut c = valid_cp.clone();
    c.inherited_event_count = c.builtin.as_ref().unwrap().next_seq + 1;
    cases.push(c);
    // 7. Corrupt TeamTaskBoard (cycle & live task depending on deleted prereq)
    let cyclic_board: crate::agent::team_task_board::TeamTaskBoard =
        serde_json::from_value(json!({
            "tasks": {
                "x": task_snap("x", 1, TeamTaskStatus::Pending, vec!["y"], vec![]),
                "y": task_snap("y", 1, TeamTaskStatus::Pending, vec!["x"], vec![]),
            }
        }))
        .unwrap();
    let mut c = valid_cp.clone();
    c.builtin.as_mut().unwrap().task_board = cyclic_board;
    cases.push(c);
    // 8. Forked checkpoint with tasks exceeding post-fork events (next_seq == inherited_event_count)
    let empty_cp = SessionProjectionRegistry::new()
        .checkpoint(&SessionLog::new("s-empty"))
        .unwrap();
    let mut one_task_board = crate::agent::team_task_board::TeamTaskBoard::default();
    one_task_board
        .compare_and_set(
            None,
            task_snap("fork-task", 1, TeamTaskStatus::Pending, vec![], vec![]),
        )
        .unwrap();
    let mut c = empty_cp.clone();
    c.session_id = "s-fork-bad".into();
    c.inherited_event_count = 5;
    c.builtin.as_mut().unwrap().next_seq = 5;
    c.builtin.as_mut().unwrap().task_board = one_task_board;
    cases.push(c);
    // 9. Non-empty inbox (next_turn and next_step) at next_seq == 0
    let mut c = empty_cp.clone();
    c.builtin
        .as_mut()
        .unwrap()
        .inbox
        .next_turn
        .push(QueuedInput {
            message_id: "q-bad-turn".into(),
            content: vec![ContentBlock::Text { text: "bad".into() }],
            source: MessageSource::User,
        });
    cases.push(c);
    let mut c = empty_cp;
    c.builtin
        .as_mut()
        .unwrap()
        .inbox
        .next_step
        .push(QueuedInput {
            message_id: "q-bad-step".into(),
            content: vec![ContentBlock::Text { text: "bad".into() }],
            source: MessageSource::User,
        });
    cases.push(c);

    for bad in cases {
        let err = reg.restore_from_checkpoint(&bad).unwrap_err();
        assert!(matches!(err, CoreError::Checkpoint(_)), "got {err:?}");
    }
    // Registry remained untouched after all rejected restores.
    assert_eq!(reg.snapshot(&full).unwrap(), baseline);

    // Truncated log: checkpoint ahead of session.next_seq() falls back cleanly.
    let truncated = SessionLog::from_events("s-rich", full.events()[..4].to_vec(), 0).unwrap();
    let mut trunc_reg = SessionProjectionRegistry::new();
    trunc_reg.restore_from_checkpoint(&valid_cp).unwrap();
    assert_eq!(
        trunc_reg.snapshot(&truncated).unwrap(),
        SessionProjectionRegistry::project(&truncated).unwrap()
    );

    // Legacy JSON without schema_version/builtin restores rows and refolds builtin from 0.
    let legacy_json = json!({
        "session_id": "s-rich",
        "rows": {
            "unit.legacy": {
                "state_version": 1,
                "as_of_seq": 2,
                "state": { "session_id": "s-rich", "inherited": 0, "count": 3, "last_seq": 2 }
            }
        }
    });
    let legacy_cp: ProjectionCheckpoint = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(
        legacy_cp.schema_version,
        PROJECTION_CHECKPOINT_SCHEMA_VERSION
    );
    assert!(legacy_cp.builtin.is_none());
    let (legacy_unit, legacy_calls) = CountingUnit::new("unit.legacy", 1);
    let mut legacy_reg = SessionProjectionRegistry::new();
    legacy_reg.register_unit(legacy_unit).unwrap();
    legacy_reg.restore_from_checkpoint(&legacy_cp).unwrap();
    let snap = legacy_reg.snapshot(&full).unwrap();
    assert_eq!(snap.tool_cards, baseline.tool_cards);
    assert_eq!(legacy_calls.load(Ordering::SeqCst), full.events().len() - 3);
}
