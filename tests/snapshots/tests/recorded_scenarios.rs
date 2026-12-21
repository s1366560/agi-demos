//! Recorded end-to-end architectural snapshot scenarios covering the unified
//! Rust AGI Stack stack: Harness + SQLite + Spill + QuickJS PTC + Builtin Tools
//! + Presenters + Zero-Copy Fork + Team DAG.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::projections::SessionProjectionRegistry;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload,
    SessionLog, SessionPersistencePort, StopReason, TeamTaskSnapshot, TeamTaskStatus, TokenUsage,
    ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolCardView, ToolExecutionPipeline};
use agistack_core::ports::CoreResult;
use agistack_harness::{HarnessConfig, HarnessRuntime, PresetCatalog};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{BuiltinToolsHost, CONCURRENCY_SAFE_BUILTIN_TOOLS};
use async_trait::async_trait;
use serde_json::json;
use tempfile::tempdir;

struct ScriptedModel {
    steps: Vec<ModelStepOutput>,
    cursor: AtomicUsize,
}

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps,
            cursor: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        let fallback = ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        };
        Ok(self.steps.get(idx).cloned().unwrap_or(fallback))
    }
}

#[tokio::test]
async fn snapshot_01_live_streaming_tools_presenters_and_sqlite_replay_parity() {
    let dir = tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("README.txt"),
        "AGI Stack unified Rust core\n",
    )
    .unwrap();

    let store = SqliteStore::open(&dir.path().join("snap1.db")).expect("sqlite");
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());
    let spills = Arc::new(store.spills());
    let builtin = Arc::new(BuiltinToolsHost::new(dir.path(), "default"));

    let model = Arc::new(ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![
                ToolCallSpec {
                    call_id: "call-read".into(),
                    name: "read".into(),
                    raw_arguments: json!({ "path": "README.txt" }).to_string(),
                },
                ToolCallSpec {
                    call_id: "call-grep".into(),
                    name: "grep".into(),
                    raw_arguments: json!({ "pattern": "unified", "path": "." }).to_string(),
                },
            ],
            stream: vec![],
            usage: Some(TokenUsage {
                prompt_tokens: 150,
                completion_tokens: 30,
                cached_tokens: 100,
                cache_write_tokens: 50,
            }),
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Found unified Rust core in README.txt.".into(),
            }],
            tool_calls: vec![],
            stream: vec![
                CompactStreamFrame::ThinkingDelta {
                    text: "Verified file content".into(),
                },
                CompactStreamFrame::TextDelta {
                    text: "Found unified Rust core in README.txt.".into(),
                },
            ],
            usage: Some(TokenUsage {
                prompt_tokens: 220,
                completion_tokens: 18,
                cached_tokens: 150,
                cache_write_tokens: 20,
            }),
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipeline.add_presenter(BuiltinToolsHost::presenter());

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        concurrency_safe_tools: CONCURRENCY_SAFE_BUILTIN_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        ..HarnessConfig::default()
    };

    let harness = HarnessRuntime::new(cfg, Arc::clone(&sessions), model)
        .with_spill(spills)
        .with_tool_provider(builtin)
        .with_pipeline(Arc::new(pipeline))
        .with_presets(Arc::new(PresetCatalog::builtin_default()));

    let res = harness
        .send_message("snap-s1", "Inspect README.txt", None)
        .await
        .expect("turn succeeds");
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(
        res.final_text.as_deref(),
        Some("Found unified Rust core in README.txt.")
    );

    // Verify projection parity on reload from SQLite.
    let live_snap = harness.snapshot("snap-s1").await.expect("live snapshot");
    let persisted = sessions.load_events("snap-s1").await.expect("load events");
    let replayed_log = SessionLog::from_events("snap-s1", persisted, 0).expect("rebuilt log");
    let mut reg = SessionProjectionRegistry::new();
    let replayed_snap = reg.snapshot(&replayed_log).expect("replayed snapshot");

    assert_eq!(live_snap.event_count, replayed_snap.event_count);
    assert_eq!(live_snap.total_usage.cache_write_tokens, 70);
    assert_eq!(
        replayed_snap.total_usage.cache_write_tokens,
        live_snap.total_usage.cache_write_tokens
    );
    assert_eq!(live_snap.tool_cards.len(), 2);
    assert!(live_snap
        .tool_cards
        .iter()
        .any(|c| matches!(c.view, Some(ToolCardView::Search { .. }))));
}

#[tokio::test]
async fn snapshot_02_spill_progressive_inspection_and_quickjs_ptc_batch() {
    let dir = tempdir().expect("tempdir");
    // Create a large file that exceeds spill threshold.
    let large_body: String = (0..300)
        .map(|i| format!("line-{i:03}: NEEDLE_TOKEN_{i} payload_padding_xxxxxxxxxxxx\n"))
        .collect();
    std::fs::write(dir.path().join("big.log"), &large_body).unwrap();

    let store = SqliteStore::open(&dir.path().join("snap2.db")).expect("sqlite");
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());
    let spills = Arc::new(store.spills());
    let builtin = Arc::new(BuiltinToolsHost::new(dir.path(), "default"));
    let ptc = Arc::new(WasmtimePtcRuntime::new());

    // Step 1: read big.log (forces SpillPreview).
    // Step 2: run QuickJS `run_code` invoking `grep` inside WASM PTC!
    // Step 3: conclude cleanly.
    let model = Arc::new(ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-big".into(),
                name: "read".into(),
                raw_arguments: json!({ "path": "big.log", "limit_lines": 400 }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-ptc".into(),
                name: "run_code".into(),
                raw_arguments: json!({
                    "program_id": "snap-ptc-grep",
                    "source": "const res = await tools.grep({ pattern: 'NEEDLE_TOKEN_250', path: 'big.log' }); return { matched: res.count, first: res.hits[0].line };"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Spill captured and QuickJS PTC located NEEDLE_TOKEN_250.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let spill_cfg = SpillPolicyConfig {
        max_inline_bytes: 2048,
    };
    let pipeline = Arc::new(ToolExecutionPipeline::new(spill_cfg));

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        default_tool_timeout_ms: 120_000,
        ..HarnessConfig::default()
    };

    let harness = HarnessRuntime::new(cfg, Arc::clone(&sessions), model)
        .with_spill(spills)
        .with_ptc(ptc)
        .with_tool_provider(builtin)
        .with_pipeline(pipeline);

    let res = harness
        .send_message("snap-s2", "Analyze big.log with PTC", None)
        .await
        .expect("ptc + spill turn succeeds");
    assert_eq!(res.reason, TurnEndReason::Completed);

    let log = harness.load_session("snap-s2").await.expect("load session");
    let has_spill_preview = log.events().iter().any(|ev| {
        if let SessionEventPayload::ToolResult { content, .. } = &ev.payload {
            content
                .iter()
                .any(|b| matches!(b, ContentBlock::SpillPreview { .. }))
        } else {
            false
        }
    });
    assert!(has_spill_preview, "large read output must spill cleanly");

    let has_ptc_result = log.events().iter().any(|ev| {
        if let SessionEventPayload::ToolResult {
            call_id,
            is_error,
            content,
            ..
        } = &ev.payload
        {
            call_id == "c-ptc"
                && !*is_error
                && content.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("251") || text.contains("matched"),
                    _ => false,
                })
        } else {
            false
        }
    });
    assert!(
        has_ptc_result,
        "QuickJS run_code must execute and return structured result"
    );
}

#[tokio::test]
async fn snapshot_03_zero_copy_sqlite_fork_and_team_dag_isolation() {
    let dir = tempdir().expect("tempdir");
    let store = SqliteStore::open(&dir.path().join("snap3.db")).expect("sqlite");
    let sessions = store.sessions();

    let mut parent = SessionLog::new("parent-dag");
    parent
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t1".into(),
                    revision: 1,
                    subject: "Build core".into(),
                    description: "Finish core invariants".into(),
                    status: TeamTaskStatus::Pending,
                    owner_id: None,
                    owner_name: None,
                    blocked_by: vec![],
                    write_scopes: vec!["crates/core".into()],
                },
            },
            100,
            None,
            vec![],
            "g0",
            false,
        )
        .unwrap();
    parent
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t1".into(),
                    revision: 2,
                    subject: "Build core".into(),
                    description: "Finish core invariants".into(),
                    status: TeamTaskStatus::InProgress,
                    owner_id: Some("a1".into()),
                    owner_name: Some("CoreAgent".into()),
                    blocked_by: vec![],
                    write_scopes: vec!["crates/core".into()],
                },
            },
            110,
            None,
            vec![],
            "g0",
            false,
        )
        .unwrap();
    parent
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t1".into(),
                    revision: 3,
                    subject: "Build core".into(),
                    description: "Finish core invariants".into(),
                    status: TeamTaskStatus::Completed,
                    owner_id: Some("a1".into()),
                    owner_name: Some("CoreAgent".into()),
                    blocked_by: vec![],
                    write_scopes: vec!["crates/core".into()],
                },
            },
            120,
            None,
            vec![],
            "g0",
            false,
        )
        .unwrap();

    sessions
        .append_events("parent-dag", parent.events())
        .await
        .expect("persist parent");

    // Zero-copy fork into child session.
    let inherited = parent.events().len() as u64;
    sessions
        .fork_session("parent-dag", "child-dag", inherited, 150)
        .expect("zero-copy fork");

    // Append child's own task DAG; forked child board is intentionally isolated from parent's prefix.
    let child_events = sessions.load_events("child-dag").await.unwrap();
    let mut child_log = SessionLog::from_events("child-dag", child_events, inherited).unwrap();
    let child_start = child_log.events().len();
    child_log
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t2".into(),
                    revision: 1,
                    subject: "Build UI".into(),
                    description: "Child session task".into(),
                    status: TeamTaskStatus::Pending,
                    owner_id: None,
                    owner_name: None,
                    blocked_by: vec![],
                    write_scopes: vec!["apps/web".into()],
                },
            },
            200,
            None,
            vec![],
            "g0",
            false,
        )
        .unwrap();
    child_log
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t2".into(),
                    revision: 2,
                    subject: "Build UI".into(),
                    description: "Child session task".into(),
                    status: TeamTaskStatus::InProgress,
                    owner_id: Some("a2".into()),
                    owner_name: Some("UiAgent".into()),
                    blocked_by: vec![],
                    write_scopes: vec!["apps/web".into()],
                },
            },
            210,
            None,
            vec![],
            "g0",
            false,
        )
        .unwrap();
    sessions
        .append_events("child-dag", &child_log.events()[child_start..])
        .await
        .unwrap();

    // Parent keeps t1 (3 events), child shares zero-copy prefix (5 events) with isolated board (only t2).
    let p_loaded = sessions.load_events("parent-dag").await.unwrap();
    let c_loaded = sessions.load_events("child-dag").await.unwrap();
    assert_eq!(p_loaded.len(), 3);
    assert_eq!(c_loaded.len(), 5);

    let mut p_reg = SessionProjectionRegistry::new();
    let mut c_reg = SessionProjectionRegistry::new();
    let p_snap = p_reg
        .snapshot(&SessionLog::from_events("parent-dag", p_loaded, 0).unwrap())
        .unwrap();
    let c_snap = c_reg
        .snapshot(&SessionLog::from_events("child-dag", c_loaded, inherited).unwrap())
        .unwrap();

    assert_eq!(p_snap.team_tasks.len(), 1);
    assert_eq!(p_snap.team_tasks[0].id, "t1");
    assert_eq!(c_snap.team_tasks.len(), 1);
    assert_eq!(c_snap.team_tasks[0].id, "t2");
}

#[tokio::test]
async fn snapshot_04_sqlite_restart_preserves_partial_answer_and_two_unconfirmed_calls() {
    use agistack_core::agent::loop_driver::recover_orphaned_tool_calls;
    use agistack_core::agent::session::{MessageSource, SessionEventPayload as Event, SurfaceOp};

    fn record(log: &mut SessionLog, payload: Event) {
        let surface = payload.is_surface_event().then_some(SurfaceOp::Append);
        log.append(payload, log.next_seq(), surface, vec![], "g0", false)
            .expect("append recorded event");
    }

    const SID: &str = "interrupted-operation";
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("snap4.db");
    let mut log = SessionLog::new(SID);
    record(&mut log, Event::TurnStart { turn: 1 });
    record(
        &mut log,
        Event::UserMessage {
            message_id: "op-original".into(),
            source: MessageSource::User,
            content: vec![ContentBlock::Text {
                text: "Save both drafts".into(),
            }],
        },
    );
    let calls = ["a", "b"].map(|id| ToolCallSpec {
        call_id: id.into(),
        name: "write".into(),
        raw_arguments: json!({"path":id}).to_string(),
    });
    record(
        &mut log,
        Event::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![],
            tool_calls: calls.to_vec(),
            stream: vec![],
            usage: None,
            interrupted: false,
        },
    );
    for call in calls {
        record(
            &mut log,
            Event::ToolCall {
                turn: 1,
                step: 1,
                call_id: call.call_id,
                name: call.name,
                raw_arguments: call.raw_arguments,
            },
        );
    }

    // The process exited after dispatch, before either reply was recorded.
    SqliteStore::open(&path)
        .expect("sqlite")
        .sessions()
        .append_events(SID, log.events())
        .await
        .expect("persist calls");
    let mut recovered = {
        let store = SqliteStore::open(&path).expect("open after interruption");
        let rows = store.sessions().load_events(SID).await.expect("load calls");
        SessionLog::from_events(SID, rows, 0).expect("recover session")
    };
    assert_eq!(
        recover_orphaned_tool_calls(&mut recovered, 1, 1, "interrupted", 5, "g0").unwrap(),
        2
    );
    let partial = CompactStreamFrame::TextDelta {
        text: "Both drafts need verification".into(),
    };
    record(
        &mut recovered,
        Event::AssistantAttempt {
            turn: 1,
            step: 2,
            stream: vec![partial.clone()],
            usage: None,
            failure_code: Some("STREAM_INTERRUPTED".into()),
            diagnostic_id: Some("attempt-2".into()),
            network_error: None,
        },
    );
    record(
        &mut recovered,
        Event::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Error,
        },
    );
    SqliteStore::open(&path)
        .expect("sqlite")
        .sessions()
        .append_events(SID, &recovered.events()[log.events().len()..])
        .await
        .expect("persist recovery");

    for _ in 0..2 {
        let store = SqliteStore::open(&path).expect("reopen sqlite");
        let rows = store
            .sessions()
            .load_events(SID)
            .await
            .expect("load recovery");
        let mut replay = SessionLog::from_events(SID, rows, 0).expect("replay");
        assert_eq!(
            recover_orphaned_tool_calls(&mut replay, 1, 1, "interrupted", 9, "g0").unwrap(),
            0
        );
        assert_eq!(replay.events(), recovered.events());
        let reviews: Vec<_> = replay
            .iter_events()
            .filter_map(|event| match &event.payload {
                Event::ToolResult {
                    turn,
                    step,
                    call_id,
                    error: Some(err),
                    ..
                } if err.outcome_unknown() => Some((*turn, *step, event.seq, call_id.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(reviews, [(1, 1, 5, "a"), (1, 1, 6, "b")]);
        assert!(replay.iter_events().any(|e| matches!(&e.payload,
            Event::AssistantAttempt {stream, ..} if stream.as_slice() == std::slice::from_ref(&partial))));
    }
}
