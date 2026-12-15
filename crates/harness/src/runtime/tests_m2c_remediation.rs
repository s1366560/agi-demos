//! Iteration 2 remediation tests covering Master Checklist Items #10C, #10D, #11, and #13:
//! - Strict zero-sleep happens-before receipt persistence on `wait_subagent` & `spawn_subagent(wait: true)`
//! - `cancel_session_for_tenant` on idle/evicted parent with active background subagents + non-poisoned `root_cancel`
//! - `SubagentMode::Fork` inheriting post-turn `WorkspaceRootChanged`
//! - Read-only `snapshot()` skipping redundant checkpoint writes while preserving tail advance & corrupt heal

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::{InMemoryProjectionCheckpointStore, InMemorySessionPersistence};
use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::projections::ProjectionCheckpoint;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, MessageSource,
    SessionEventEnvelope, SessionEventPayload, SessionMetaUpdate, SessionPersistencePort,
    StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::subagent::{
    SubagentCapabilities, SubagentMode, SubagentProvider, SubagentStatus,
};
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort};
use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;
use crate::subagent_tools::SubagentSpawnRequest;

struct SimpleTextModel(&'static str);
#[async_trait]
impl SurfaceModelPort for SimpleTextModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: self.0.into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

#[tokio::test]
async fn wait_subagent_and_spawn_wait_true_guarantee_happens_before_receipt_visibility() {
    struct FastExternal;
    #[async_trait]
    impl SubagentProvider for FastExternal {
        fn provider_name(&self) -> &str {
            "fast-ext"
        }
        async fn run_external(
            &self,
            child_session_id: &str,
            _prompt: &[ContentBlock],
            _capabilities: &SubagentCapabilities,
        ) -> CoreResult<(String, String)> {
            tokio::time::sleep(Duration::from_millis(2)).await;
            Ok((format!("done:{child_session_id}"), "completed".into()))
        }
    }

    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(SimpleTextModel("lead-ok")),
    )
    .into_arc();
    rt.register_subagent_provider(Arc::new(FastExternal));
    rt.send_message("lead-hb", "init", None).await.unwrap();

    // 15 iterations: ZERO sleep after `wait_subagent` MUST observe persisted receipt immediately.
    for i in 0..15usize {
        let mut req = SubagentSpawnRequest::simple("lead-hb", format!("task-{i}"), None, 1);
        req.mode = SubagentMode::External;
        req.external_backend = Some("fast-ext".into());
        req.role = Some(format!("worker-{i}"));
        req.wait = false;

        let launched = rt.spawn_subagent_managed(req, None).await.unwrap();
        let settled = rt
            .wait_subagent("lead-hb", &launched.path, None)
            .await
            .unwrap();
        assert!(!settled.failed);

        // ZERO sleep: receipt MUST already be in persisted SessionLog and snapshot!
        let snap = rt.snapshot("lead-hb").await.unwrap();
        assert_eq!(
            snap.pending_inbox_next_turn,
            i + 1,
            "iteration {i}: pending_inbox_next_turn must reflect persisted receipt immediately"
        );
        let log = rt.load_session("lead-hb").await.unwrap();
        let found = log.iter_events().any(|e| {
            matches!(
                &e.payload,
                SessionEventPayload::InboxSpliced { inserted, .. }
                    if inserted.iter().any(|q| matches!(
                        &q.source,
                        MessageSource::SubagentSettled { sender_session_id, .. }
                            if sender_session_id == &settled.child_session_id
                    ))
            )
        });
        assert!(
            found,
            "iteration {i}: SubagentSettled receipt missing immediately after wait_subagent"
        );
    }

    // Also verify `wait: true` completes without deadlock and persists receipt immediately.
    let mut sync_req = SubagentSpawnRequest::simple("lead-hb", "sync-task", None, 1);
    sync_req.mode = SubagentMode::External;
    sync_req.external_backend = Some("fast-ext".into());
    sync_req.role = Some("sync-worker".into());
    sync_req.wait = true;
    let out = rt.spawn_subagent_managed(sync_req, None).await.unwrap();
    assert_eq!(out.status, "settled");
    let snap = rt.snapshot("lead-hb").await.unwrap();
    assert_eq!(snap.pending_inbox_next_turn, 16);
}

struct CancellableSlowModel(&'static str);
#[async_trait]
impl SurfaceModelPort for CancellableSlowModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "quick".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        let is_slow = req.messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains(self.0)))
        });
        if !is_slow {
            return self.generate_step(req.header, req.messages).await;
        }
        let tok = CancellationToken::new();
        let _g = cancel.map(|c| {
            let t = tok.clone();
            c.on_cancel_guard(move || t.cancel())
        });
        tokio::select! {
            _ = tok.cancelled() => Err(CoreError::Cancelled("aborted child".into())),
            _ = tokio::time::sleep(Duration::from_secs(10)) => self.generate_step(req.header, req.messages).await,
        }
    }
}

#[tokio::test]
async fn cancel_session_for_tenant_cancels_active_bg_subagents_when_parent_idle_or_evicted_and_fails_closed(
) {
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            max_cached_slots: 1,
            slot_idle_ttl_secs: 0,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(CancellableSlowModel("SLOW_CHILD")),
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("idle-p", "tenant-a", None, None, None)
        .await
        .unwrap();
    rt.send_message_with_attachments_for_tenant("idle-p", "tenant-a", "init", None, &[])
        .await
        .unwrap();

    let mut req = SubagentSpawnRequest::simple("idle-p", "SLOW_CHILD work", None, 1);
    req.role = Some("bg-worker".into());
    req.wait = false;
    let child = rt
        .spawn_subagent_managed(req, Some("tenant-a"))
        .await
        .unwrap();
    assert_eq!(child.status, "active");

    // Wrong tenant must fail closed and leave background child running.
    assert!(!rt.cancel_session_for_tenant("idle-p", "tenant-b").await);

    // Evict idle parent slot completely before cancelling.
    let _ = rt.evict_idle_slots().await;
    assert!(
        rt.actors.get_existing("idle-p").await.is_none(),
        "parent slot must be evicted to prove evicted-parent cancel path"
    );

    // Owning tenant cancels active background descendant even when parent is idle & evicted!
    assert!(rt.cancel_session_for_tenant("idle-p", "tenant-a").await);
    let settled = rt.wait_subagent("idle-p", &child.path, None).await.unwrap();
    assert_eq!(settled.stop_reason, "aborted");

    // Subsequent cancel on idle parent with no active children must return false.
    assert!(!rt.cancel_session_for_tenant("idle-p", "tenant-a").await);

    // tree.root_cancel MUST NOT be poisoned: future subagents on Turn 2 run cleanly!
    let mut req2 = SubagentSpawnRequest::simple("idle-p", "fast second child", None, 1);
    req2.role = Some("worker-2".into());
    req2.wait = true;
    let out2 = rt
        .spawn_subagent_managed(req2, Some("tenant-a"))
        .await
        .unwrap();
    assert_eq!(out2.status, "settled");
    assert_eq!(out2.reason, "completed");
}

#[tokio::test]
async fn subagent_mode_fork_inherits_post_turn_workspace_root_changed() {
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(SimpleTextModel("ok")),
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant(
        "p-ws-fork",
        "default",
        None,
        None,
        Some("/ws/initial".into()),
    )
    .await
    .unwrap();
    rt.send_message_with_attachments_for_tenant("p-ws-fork", "default", "turn-1", None, &[])
        .await
        .unwrap();

    // Switch workspace AFTER Turn 1's TurnEnd boundary.
    assert!(rt
        .update_session_meta_for_tenant(
            "p-ws-fork",
            "default",
            &SessionMetaUpdate {
                title: None,
                workspace_root: Some("/ws/switched".into()),
                pinned: None,
                archived: None,
            },
        )
        .await
        .unwrap());

    // 1. Spawn mode child inherits `/ws/switched`.
    let mut spawn_req = SubagentSpawnRequest::simple("p-ws-fork", "spawn work", None, 1);
    spawn_req.mode = SubagentMode::Spawn;
    spawn_req.wait = true;
    let spawn_out = rt
        .spawn_subagent_managed(spawn_req, Some("default"))
        .await
        .unwrap();
    assert_eq!(
        rt.effective_workspace_root(&spawn_out.child_session_id)
            .await
            .unwrap()
            .as_deref(),
        Some("/ws/switched")
    );

    // 2. Fork mode child ALSO inherits `/ws/switched` (not stale `/ws/initial`!).
    let mut fork_req = SubagentSpawnRequest::simple("p-ws-fork", "fork work", None, 1);
    fork_req.mode = SubagentMode::Fork;
    fork_req.wait = true;
    let fork_out = rt
        .spawn_subagent_managed(fork_req, Some("default"))
        .await
        .unwrap();
    assert_eq!(
        rt.effective_workspace_root(&fork_out.child_session_id)
            .await
            .unwrap()
            .as_deref(),
        Some("/ws/switched")
    );
    assert_eq!(
        rt.snapshot(&fork_out.child_session_id)
            .await
            .unwrap()
            .workspace_root
            .as_deref(),
        Some("/ws/switched")
    );

    // 3. When parent did NOT switch workspace after Turn 1, Fork appends ZERO duplicate WorkspaceRootChanged.
    rt.create_session_header_if_absent_for_tenant(
        "p-ws-same",
        "default",
        None,
        None,
        Some("/ws/stable".into()),
    )
    .await
    .unwrap();
    rt.send_message_with_attachments_for_tenant("p-ws-same", "default", "turn-1", None, &[])
        .await
        .unwrap();
    let mut fork_same = SubagentSpawnRequest::simple("p-ws-same", "fork stable", None, 1);
    fork_same.mode = SubagentMode::Fork;
    fork_same.wait = true;
    let same_out = rt
        .spawn_subagent_managed(fork_same, Some("default"))
        .await
        .unwrap();
    let same_log = rt.load_session(&same_out.child_session_id).await.unwrap();
    let ws_events = same_log
        .iter_events()
        .filter(|e| matches!(e.payload, SessionEventPayload::WorkspaceRootChanged { .. }))
        .count();
    assert_eq!(
        ws_events, 1,
        "must not duplicate unchanged WorkspaceRootChanged on Fork"
    );
}

#[tokio::test]
async fn readonly_snapshot_skips_redundant_checkpoint_writes_while_preserving_tail_advance_and_heal(
) {
    struct CountingPersistence {
        inner: InMemorySessionPersistence,
        load_events_calls: AtomicUsize,
        load_range_calls: AtomicUsize,
    }
    #[async_trait]
    impl SessionPersistencePort for CountingPersistence {
        async fn append_events(
            &self,
            session_id: &str,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            self.inner.append_events(session_id, events).await
        }
        async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.load_events_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.load_events(session_id).await
        }
        async fn load_events_range(
            &self,
            session_id: &str,
            from_seq: u64,
            limit: Option<u64>,
        ) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.load_range_calls.fetch_add(1, Ordering::SeqCst);
            self.inner
                .load_events_range(session_id, from_seq, limit)
                .await
        }
        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            self.inner.list_session_ids().await
        }
        async fn write_header(
            &self,
            header: &agistack_core::agent::session::SessionHeader,
        ) -> CoreResult<()> {
            self.inner.write_header(header).await
        }
        async fn read_header(
            &self,
            session_id: &str,
        ) -> CoreResult<Option<agistack_core::agent::session::SessionHeader>> {
            self.inner.read_header(session_id).await
        }
    }

    struct CountingCheckpoints {
        inner: InMemoryProjectionCheckpointStore,
        save_calls: AtomicUsize,
    }
    #[async_trait]
    impl ProjectionCheckpointPort for CountingCheckpoints {
        async fn save_projection_checkpoint(
            &self,
            checkpoint: &ProjectionCheckpoint,
        ) -> CoreResult<()> {
            self.save_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.save_projection_checkpoint(checkpoint).await
        }
        async fn load_projection_checkpoint(
            &self,
            session_id: &str,
        ) -> CoreResult<Option<ProjectionCheckpoint>> {
            self.inner.load_projection_checkpoint(session_id).await
        }
        async fn delete_projection_checkpoint(&self, session_id: &str) -> CoreResult<()> {
            self.inner.delete_projection_checkpoint(session_id).await
        }
    }

    let store = Arc::new(CountingPersistence {
        inner: InMemorySessionPersistence::new(),
        load_events_calls: AtomicUsize::new(0),
        load_range_calls: AtomicUsize::new(0),
    });
    let cp_store = Arc::new(CountingCheckpoints {
        inner: InMemoryProjectionCheckpointStore::new(),
        save_calls: AtomicUsize::new(0),
    });

    let rt1 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleTextModel("hi")),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _)
    .into_arc();

    rt1.send_message("s-ro-cp", "hello", None).await.unwrap();
    cp_store.save_calls.store(0, Ordering::SeqCst);

    // 1. Warm repeated read-only snapshots: 0 checkpoint writes!
    for _ in 0..3 {
        let _ = rt1.snapshot("s-ro-cp").await.unwrap();
    }
    assert_eq!(cp_store.save_calls.load(Ordering::SeqCst), 0);

    // 2. Cold read-only snapshot on fresh runtime: 0 writes, 0 full loads, 1 tail range load!
    store.load_events_calls.store(0, Ordering::SeqCst);
    store.load_range_calls.store(0, Ordering::SeqCst);
    let rt2 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleTextModel("hi")),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _)
    .into_arc();
    let snap_cold = rt2.snapshot("s-ro-cp").await.unwrap();
    assert_eq!(cp_store.save_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.load_events_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.load_range_calls.load(Ordering::SeqCst), 1);

    // 3. Direct tail append advances watermark by +1 -> triggers strictly 1 save!
    let next_seq = snap_cold.event_count as u64;
    let tail_ev = SessionEventEnvelope {
        seq: next_seq,
        timestamp_ms: 999,
        ignorable: false,
        surface_op: None,
        source_event_seqs: vec![],
        generation_digest: "ext".into(),
        payload: SessionEventPayload::WorkspaceRootChanged {
            workspace_root: "/ws/ext".into(),
        },
    };
    store
        .inner
        .append_events("s-ro-cp", &[tail_ev])
        .await
        .unwrap();
    let snap_adv = rt2.snapshot("s-ro-cp").await.unwrap();
    assert_eq!(snap_adv.workspace_root.as_deref(), Some("/ws/ext"));
    assert_eq!(cp_store.save_calls.load(Ordering::SeqCst), 1);
    assert_eq!(store.load_events_calls.load(Ordering::SeqCst), 0);

    // 4. Subsequent read-only snapshot writes 0 additional times.
    let _ = rt2.snapshot("s-ro-cp").await.unwrap();
    assert_eq!(cp_store.save_calls.load(Ordering::SeqCst), 1);

    // 5. Corrupt checkpoint heals via full replay and persists healed checkpoint.
    let mut corrupt = cp_store
        .inner
        .load_projection_checkpoint("s-ro-cp")
        .await
        .unwrap()
        .unwrap();
    if let Some(ref mut b) = corrupt.builtin {
        b.next_seq = 9_999;
    }
    cp_store
        .inner
        .save_projection_checkpoint(&corrupt)
        .await
        .unwrap();
    let rt3 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleTextModel("hi")),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _)
    .into_arc();
    let healed = rt3.snapshot("s-ro-cp").await.unwrap();
    assert_eq!(healed.event_count, snap_adv.event_count);
    assert_eq!(store.load_events_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cp_store.save_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn wait_subagent_succeeds_immediately_when_wait_false_child_settled_with_zero_receivers() {
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(SimpleTextModel("fast-child-summary")),
    )
    .into_arc();
    rt.send_message("lead-zrx", "init", None).await.unwrap();

    let mut req = SubagentSpawnRequest::simple("lead-zrx", "quick background work", None, 1);
    req.mode = SubagentMode::Spawn;
    req.role = Some("bg-fast".into());
    req.wait = false;
    let launched = rt.spawn_subagent_managed(req, None).await.unwrap();

    // Poll until child finishes while settled_channels has ZERO live watch receivers!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let items = rt.list_subagents("lead-zrx");
        if items
            .iter()
            .any(|s| s.path == launched.path && s.status == SubagentStatus::Settled)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "wait:false child never settled"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let settled = tokio::time::timeout(
        Duration::from_millis(500),
        rt.wait_subagent("lead-zrx", &launched.path, None),
    )
    .await
    .expect("wait_subagent must NOT hang when child settled with 0 watch receivers")
    .unwrap();
    assert!(!settled.failed);
    assert_eq!(settled.child_session_id, launched.child_session_id);
    assert!(settled.summary.contains("fast-child-summary"));

    let snap = rt.snapshot("lead-zrx").await.unwrap();
    assert_eq!(snap.pending_inbox_next_turn, 1);
    let log = rt.load_session("lead-zrx").await.unwrap();
    let has_receipt = log.iter_events().any(|e| {
        matches!(
            &e.payload,
            SessionEventPayload::InboxSpliced { inserted, .. }
                if inserted.iter().any(|q| matches!(
                    &q.source,
                    MessageSource::SubagentSettled { sender_session_id, .. }
                        if sender_session_id == &settled.child_session_id
                ))
        )
    });
    assert!(has_receipt, "SubagentSettled receipt must be persisted");
}

#[tokio::test]
async fn parent_agent_turn_spawn_wait_false_then_wait_subagent_tool_never_times_out() {
    struct TwoStepSpawnWaitModel {
        parent_step: AtomicUsize,
        child_done: Arc<std::sync::atomic::AtomicBool>,
    }
    #[async_trait]
    impl SurfaceModelPort for TwoStepSpawnWaitModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let is_child = messages.iter().any(|m| {
                m.content.iter().any(
                    |b| matches!(b, ContentBlock::Text { text } if text.contains("CHILD_JOB_42")),
                )
            });
            if is_child {
                self.child_done.store(true, Ordering::SeqCst);
                return Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "CHILD_RESULT_99".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                });
            }
            let step = self.parent_step.fetch_add(1, Ordering::SeqCst);
            match step {
                0 => Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-spawn".into(),
                        name: "spawn_subagent".into(),
                        raw_arguments:
                            r#"{"prompt":"CHILD_JOB_42","role":"worker","mode":"spawn","wait":false}"#
                                .into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                }),
                1 => {
                    // Let background child settle completely with 0 active watch receivers!
                    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
                    while !self.child_done.load(Ordering::SeqCst)
                        && tokio::time::Instant::now() < dl
                    {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(ModelStepOutput {
                        content: vec![],
                        tool_calls: vec![ToolCallSpec {
                            call_id: "c-wait".into(),
                            name: "wait_subagent".into(),
                            raw_arguments: r#"{"target":"lead/worker"}"#.into(),
                        }],
                        stream: vec![],
                        usage: None,
                        stop_reason: Some(StopReason::ToolUse),
                        resolved_route: None,
                    })
                }
                _ => Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "parent-complete".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                }),
            }
        }
    }

    let child_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            default_tool_timeout_ms: 500,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(TwoStepSpawnWaitModel {
            parent_step: AtomicUsize::new(0),
            child_done,
        }),
    )
    .into_arc();

    let res = rt
        .send_message("lead-tool-wait", "run parent", None)
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    let log = rt.load_session("lead-tool-wait").await.unwrap();
    let wait_result = log
        .iter_events()
        .find_map(|e| match &e.payload {
            SessionEventPayload::ToolResult {
                call_id,
                is_error,
                content,
                ..
            } if call_id == "c-wait" => Some((*is_error, format!("{content:?}"))),
            _ => None,
        })
        .expect("wait_subagent ToolResult must be persisted");
    assert!(
        !wait_result.0,
        "wait_subagent must succeed without TOOL_TIMEOUT; got: {}",
        wait_result.1
    );
    assert!(
        wait_result.1.contains("CHILD_RESULT_99"),
        "wait_subagent result must include child summary; got: {}",
        wait_result.1
    );
}

#[tokio::test]
async fn cancel_idle_parent_then_wait_child_and_already_settled_grandchild_never_hangs() {
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            max_subagent_depth: 4,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(CancellableSlowModel("HOLD_DESC")),
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("lead-gc", "default", None, None, None)
        .await
        .unwrap();
    rt.send_message_with_attachments_for_tenant("lead-gc", "default", "init", None, &[])
        .await
        .unwrap();

    let mut child_req = SubagentSpawnRequest::simple("lead-gc", "HOLD_DESC child", None, 1);
    child_req.mode = SubagentMode::Spawn;
    child_req.role = Some("child".into());
    child_req.wait = false;
    let child = rt
        .spawn_subagent_managed(child_req, Some("default"))
        .await
        .unwrap();

    let mut gc_req = SubagentSpawnRequest::simple(&child.child_session_id, "HOLD_DESC gc", None, 2);
    gc_req.mode = SubagentMode::Spawn;
    gc_req.role = Some("gc".into());
    gc_req.wait = false;
    let gc = rt
        .spawn_subagent_managed(gc_req, Some("default"))
        .await
        .unwrap();

    assert!(rt.cancel_session_for_tenant("lead-gc", "default").await);

    let child_settled = tokio::time::timeout(
        Duration::from_millis(500),
        rt.wait_subagent("lead-gc", &child.path, None),
    )
    .await
    .expect("wait_subagent(child) must not hang")
    .unwrap();
    assert_eq!(child_settled.stop_reason, "aborted");

    // Grandchild settled earlier with 0 active watch receivers: wait_subagent MUST still return immediately!
    let gc_settled = tokio::time::timeout(
        Duration::from_millis(500),
        rt.wait_subagent("lead-gc", &gc.path, None),
    )
    .await
    .expect("wait_subagent(grandchild) must not hang when settled with 0 watch receivers")
    .unwrap();
    assert_eq!(gc_settled.stop_reason, "aborted");
}
