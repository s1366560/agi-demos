//! Iteration 2 concurrency & durability regression tests covering Master Checklist Item #5:
//! post-turn steer straggler Dekker flush + idle wakeup, concurrent idle steers,
//! lazy Turn-1 tenant normalization, non-destructive `SessionInbox`, and zero zombie slots.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, InboxTarget, MessageSource, QueuedInput,
    SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, StopReason, TurnEndReason,
};
use agistack_core::agent::subagent::SubagentSettledEvent;
use agistack_core::ports::CoreResult;
use async_trait::async_trait;
use tokio::sync::Notify;

use crate::runtime::actor_registry::{SessionInbox, SessionSlot};
use crate::runtime::durable_inbox::{DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox};
use crate::runtime::subagent_storage::deliver_parent_receipt;
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;

#[tokio::test]
async fn post_turn_steer_straggler_during_flush_persists_and_triggers_idle_wakeup() {
    struct DelayedFlushPersistence {
        inner: InMemorySessionPersistence,
        delay_armed: AtomicBool,
        flush_entered: Arc<Notify>,
        flush_release: Arc<Notify>,
    }

    #[async_trait]
    impl SessionPersistencePort for DelayedFlushPersistence {
        async fn append_events(
            &self,
            session_id: &str,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            if events
                .iter()
                .any(|e| matches!(e.payload, SessionEventPayload::TurnEnd { .. }))
                && self.delay_armed.swap(false, Ordering::SeqCst)
            {
                let resume = self.flush_release.notified();
                self.flush_entered.notify_one();
                resume.await;
            }
            self.inner.append_events(session_id, events).await
        }

        async fn append_events_for_tenant(
            &self,
            session_id: &str,
            expected_tenant: &str,
            events: &[SessionEventEnvelope],
        ) -> CoreResult<()> {
            if events
                .iter()
                .any(|e| matches!(e.payload, SessionEventPayload::TurnEnd { .. }))
                && self.delay_armed.swap(false, Ordering::SeqCst)
            {
                let resume = self.flush_release.notified();
                self.flush_entered.notify_one();
                resume.await;
            }
            self.inner
                .append_events_for_tenant(session_id, expected_tenant, events)
                .await
        }

        async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.inner.load_events(session_id).await
        }

        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            self.inner.list_session_ids().await
        }

        async fn write_header(&self, header: &SessionHeader) -> CoreResult<()> {
            self.inner.write_header(header).await
        }

        async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
            self.inner.create_header_if_absent(header).await
        }

        async fn read_header(&self, session_id: &str) -> CoreResult<Option<SessionHeader>> {
            self.inner.read_header(session_id).await
        }

        async fn update_session_meta(
            &self,
            session_id: &str,
            update: &SessionMetaUpdate,
            now_ms: u64,
        ) -> CoreResult<bool> {
            self.inner
                .update_session_meta(session_id, update, now_ms)
                .await
        }
    }

    struct RecordingModel {
        calls: AtomicUsize,
        seen_texts: Arc<Mutex<Vec<String>>>,
        turn2_done: Arc<Notify>,
    }

    #[async_trait]
    impl SurfaceModelPort for RecordingModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n >= 1 {
                let mut seen = self.seen_texts.lock().unwrap();
                for m in messages {
                    for b in &m.content {
                        if let ContentBlock::Text { text } = b {
                            seen.push(text.clone());
                        }
                    }
                }
                self.turn2_done.notify_waiters();
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: format!("reply-{n}"),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let flush_entered = Arc::new(Notify::new());
    let flush_release = Arc::new(Notify::new());
    let turn2_done = Arc::new(Notify::new());
    let seen_texts = Arc::new(Mutex::new(Vec::new()));

    let store = Arc::new(DelayedFlushPersistence {
        inner: InMemorySessionPersistence::new(),
        delay_armed: AtomicBool::new(true),
        flush_entered: Arc::clone(&flush_entered),
        flush_release: Arc::clone(&flush_release),
    });
    let model = Arc::new(RecordingModel {
        calls: AtomicUsize::new(0),
        seen_texts: Arc::clone(&seen_texts),
        turn2_done: Arc::clone(&turn2_done),
    });
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        model,
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-straggler", "default", None, None, None)
        .await
        .unwrap();

    let entered_wait = flush_entered.notified();
    let rt_t1 = Arc::clone(&rt);
    let t1 = tokio::spawn(async move {
        rt_t1
            .send_message_with_attachments_for_tenant("s-straggler", "default", "turn-1", None, &[])
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered_wait)
        .await
        .expect("Turn 1 must enter post-turn flush");

    // Fire 8 concurrent steers RIGHT inside Turn 1's post-turn SQLite flush!
    let mut steer_handles = Vec::new();
    for i in 0..8usize {
        let rt_s = Arc::clone(&rt);
        steer_handles.push(tokio::spawn(async move {
            rt_s.steer_message_for_tenant("s-straggler", "default", &format!("straggler-{i}"))
                .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    flush_release.notify_waiters();

    t1.await.unwrap().unwrap();
    for h in steer_handles {
        h.await.unwrap().unwrap();
    }

    // All 8 stragglers must be durably persisted (0 stranded in RAM) AND processed by wakeup turn.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let seen = seen_texts.lock().unwrap().clone();
        if (0..8).all(|i| seen.iter().any(|t| t == &format!("straggler-{i}"))) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "idle wakeup turn failed to process all 8 post-turn stragglers; seen={seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let slot = rt.actors.get_existing("s-straggler").await.unwrap();
    assert!(
        slot.inbox.is_empty(),
        "zero stragglers may remain stranded in RAM"
    );
}

#[tokio::test]
async fn concurrent_idle_steers_all_persist_before_ok_and_coalesce_wakeup() {
    struct IdleEchoModel {
        seen: Arc<Mutex<Vec<String>>>,
        turn_gate: Arc<Notify>,
    }
    #[async_trait]
    impl SurfaceModelPort for IdleEchoModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.turn_gate.notified().await;
            let mut g = self.seen.lock().unwrap();
            for m in messages {
                for b in &m.content {
                    if let ContentBlock::Text { text } = b {
                        g.push(text.clone());
                    }
                }
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "processed idle steers".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let store = Arc::new(InMemorySessionPersistence::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let turn_gate = Arc::new(Notify::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(IdleEchoModel {
            seen: Arc::clone(&seen),
            turn_gate: Arc::clone(&turn_gate),
        }),
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-idle-race", "default", None, None, None)
        .await
        .unwrap();

    // Fire 6 concurrent idle steers before wakeup turn is released (simulating immediate crash!).
    let futs = (0..6usize).map(|i| {
        let rt_c = Arc::clone(&rt);
        async move {
            rt_c.steer_message_for_tenant("s-idle-race", "default", &format!("idle-steer-{i}"))
                .await
        }
    });
    for res in futures::future::join_all(futs).await {
        res.unwrap();
    }

    // Simulated immediate restart: inspect persisted events directly on a fresh runtime!
    let persisted = store.load_events("s-idle-race").await.unwrap();
    let persisted_texts: Vec<String> = persisted
        .iter()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::InboxSpliced { inserted, .. } => Some(
                inserted
                    .iter()
                    .flat_map(|q| q.content.iter())
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .flatten()
        .collect();
    for i in 0..6usize {
        assert!(
            persisted_texts.contains(&format!("idle-steer-{i}")),
            "idle-steer-{i} MUST be durably persisted before Ok(()) returns! got={persisted_texts:?}"
        );
    }

    // Release wakeup turn and confirm all 6 steers are seen by the LLM.
    turn_gate.notify_waiters();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let cur = seen.lock().unwrap().clone();
        if (0..6).all(|i| cur.iter().any(|t| t == &format!("idle-steer-{i}"))) {
            break;
        }
        turn_gate.notify_waiters();
        assert!(
            tokio::time::Instant::now() < deadline,
            "wakeup turn did not process all 6 idle steers; seen={cur:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn lazy_turn1_normalizes_default_tenant_for_receipts_steers_and_cancel() {
    struct BarrierModel {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        step: AtomicUsize,
        saw_steer: Arc<AtomicBool>,
    }
    #[async_trait]
    impl SurfaceModelPort for BarrierModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                let resume = self.release.notified();
                self.entered.notify_waiters();
                resume.await;
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "step1".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            } else {
                if messages.iter().any(|m| {
                    m.content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Text { text } if text == "lazy-steer"))
                }) {
                    self.saw_steer.store(true, Ordering::SeqCst);
                }
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "step2".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let saw_steer = Arc::new(AtomicBool::new(false));
    let store = Arc::new(InMemorySessionPersistence::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        store,
        Arc::new(BarrierModel {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            step: AtomicUsize::new(0),
            saw_steer: Arc::clone(&saw_steer),
        }),
    )
    .into_arc();

    // Intentionally DO NOT call create_session_header before Turn 1!
    let wait_entered = entered.notified();
    let rt_t1 = Arc::clone(&rt);
    let t1 = tokio::spawn(async move { rt_t1.send_message("lazy-t1", "hello", None).await });
    tokio::time::timeout(Duration::from_secs(5), wait_entered)
        .await
        .unwrap();

    // Push BOTH a tenant-"default" steer AND a tenant-"default" SubagentSettled receipt during lazy Turn 1.
    rt.steer_message_for_tenant("lazy-t1", "default", "lazy-steer")
        .await
        .unwrap();
    deliver_parent_receipt(
        &rt,
        "lazy-t1",
        Some("default"),
        &SubagentSettledEvent {
            path: "lead/w".into(),
            child_session_id: "sub-lazy".into(),
            parent_path: "lead".into(),
            summary: "lazy-receipt-ok".into(),
            stop_reason: "completed".into(),
            failed: false,
        },
    )
    .await;

    release.notify_waiters();
    let res = t1.await.unwrap().unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert!(
        saw_steer.load(Ordering::SeqCst),
        "lazy Turn 1 must normalize missing header tenant to default so mid-turn steers are NOT dropped"
    );
    let log = rt.load_session("lazy-t1").await.unwrap();
    let has_receipt = log.iter_events().any(|e| {
        matches!(
            &e.payload,
            SessionEventPayload::InboxSpliced { inserted, .. }
                if inserted.iter().any(|q| matches!(
                    &q.source,
                    MessageSource::SubagentSettled { summary, .. } if summary == "lazy-receipt-ok"
                ))
        )
    });
    assert!(
        has_receipt,
        "lazy Turn 1 must preserve default-tenant SubagentSettled receipts"
    );
}

#[test]
fn session_inbox_drain_never_discards_other_tenant_items() {
    let inbox = SessionInbox::new();
    let mk = |id: &str| QueuedInput {
        message_id: id.into(),
        content: vec![ContentBlock::Text { text: id.into() }],
        source: MessageSource::User,
    };
    let s1 = inbox.push(InboxTarget::NextStep, mk("a1"), Some("tenant-a".into()));
    let s2 = inbox.push(InboxTarget::NextStep, mk("b1"), Some("tenant-b".into()));
    let s3 = inbox.push(InboxTarget::NextTurn, mk("d1"), Some("default".into()));
    assert!(s1 < s2 && s2 < s3);

    let drained_a = inbox.drain_all_for_tenant(Some("tenant-a"));
    assert_eq!(drained_a.len(), 1);
    assert_eq!(drained_a[0].input.message_id, "a1");
    assert!(!inbox.is_empty());

    let drained_b = inbox.drain_target_for_tenant(InboxTarget::NextStep, Some("tenant-b"));
    assert_eq!(drained_b.len(), 1);
    assert_eq!(drained_b[0].input.message_id, "b1");

    // `None` active tenant matches `"default"` items without discarding other tenants.
    let drained_default = inbox.drain_all_for_tenant(None);
    assert_eq!(drained_default.len(), 1);
    assert_eq!(drained_default[0].input.message_id, "d1");
    assert!(inbox.is_empty());
}

#[tokio::test]
async fn deliver_parent_receipt_and_steer_do_not_recreate_zombie_slots_on_deleted_session() {
    struct OkModel;
    #[async_trait]
    impl SurfaceModelPort for OkModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let store = Arc::new(InMemorySessionPersistence::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(OkModel),
    )
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-del-zombie", "default", None, None, None)
        .await
        .unwrap();
    rt.send_message_with_attachments_for_tenant("s-del-zombie", "default", "hi", None, &[])
        .await
        .unwrap();
    assert!(rt
        .delete_session_for_tenant("s-del-zombie", "default")
        .await
        .unwrap());
    assert_eq!(rt.cached_slot_count().await, 0);

    deliver_parent_receipt(
        &rt,
        "s-del-zombie",
        Some("default"),
        &SubagentSettledEvent {
            path: "lead/c".into(),
            child_session_id: "sub-z".into(),
            parent_path: "lead".into(),
            summary: "late".into(),
            stop_reason: "completed".into(),
            failed: false,
        },
    )
    .await;
    deliver_parent_receipt(
        &rt,
        "s-del-zombie",
        None,
        &SubagentSettledEvent {
            path: "lead/c2".into(),
            child_session_id: "sub-z2".into(),
            parent_path: "lead".into(),
            summary: "late2".into(),
            stop_reason: "completed".into(),
            failed: false,
        },
    )
    .await;
    assert!(rt
        .steer_message_for_tenant("s-del-zombie", "default", "ghost")
        .await
        .is_err());
    assert!(rt.steer_message("s-del-zombie", "ghost2").await.is_err());
    assert_eq!(
        rt.cached_slot_count().await,
        0,
        "deleted session MUST NOT recreate zombie slots"
    );
    assert!(store.load_events("s-del-zombie").await.unwrap().is_empty());
}

#[tokio::test]
async fn tenant_scoped_steer_and_receipt_racing_delete_leave_zero_zombie_slots_and_zero_ghosts() {
    use super::tests_m2c_iter3_durability::{PauseAfterReadHeaderPersistence, RecordingModel};

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let durable = Arc::new(InMemoryDurableInbox::new());
    let store = Arc::new(PauseAfterReadHeaderPersistence {
        inner: InMemorySessionPersistence::new(),
        target_session: "s-toctou-del".into(),
        pause_remaining: AtomicUsize::new(0),
        paused_count: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(RecordingModel {
            seen: Arc::clone(&seen),
        }),
    )
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-toctou-del", "tenant-a", None, None, None)
        .await
        .unwrap();

    // Pause both callers strictly AFTER `verify_session_tenant` succeeds and BEFORE `slot_for`.
    store.pause_remaining.store(2, Ordering::SeqCst);
    let rt_steer = Arc::clone(&rt);
    let steer_task = tokio::spawn(async move {
        rt_steer
            .steer_message_for_tenant("s-toctou-del", "tenant-a", "GHOST_STEER_1")
            .await
    });
    let rt_rcpt = Arc::clone(&rt);
    let rcpt_task = tokio::spawn(async move {
        deliver_parent_receipt(
            &rt_rcpt,
            "s-toctou-del",
            Some("tenant-a"),
            &SubagentSettledEvent {
                path: "lead/w".into(),
                child_session_id: "sub-ghost".into(),
                parent_path: "lead".into(),
                summary: "GHOST_RECEIPT_1".into(),
                stop_reason: "aborted".into(),
                failed: true,
            },
        )
        .await;
    });

    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while store.paused_count.load(Ordering::SeqCst) < 2 {
        assert!(tokio::time::Instant::now() < dl, "callers did not pause");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(rt
        .delete_session_for_tenant("s-toctou-del", "tenant-a")
        .await
        .unwrap());
    release.notify_waiters();

    assert!(steer_task.await.unwrap().is_err());
    rcpt_task.await.unwrap();
    assert_eq!(rt.cached_slot_count().await, 0);
    assert!(durable.is_empty());

    // Same tenant recreates the session ID and runs Turn 1: ZERO ghosts!
    rt.create_session_header_if_absent_for_tenant("s-toctou-del", "tenant-a", None, None, None)
        .await
        .unwrap();
    rt.send_message_with_attachments_for_tenant(
        "s-toctou-del",
        "tenant-a",
        "FRESH_TURN",
        None,
        &[],
    )
    .await
    .unwrap();
    let seen_now = seen.lock().unwrap().clone();
    assert!(seen_now.iter().any(|t| t == "FRESH_TURN"));
    assert!(
        !seen_now
            .iter()
            .any(|t| t.contains("GHOST_STEER") || t.contains("GHOST_RECEIPT")),
        "recreated session must observe ZERO ghost steers or receipts; seen={seen_now:?}"
    );
}

#[tokio::test]
async fn stale_tenant_flush_and_idle_wakeup_never_delete_or_evict_cross_tenant_reclaimed_slot() {
    use super::tests_m2c_iter3_durability::{OkModel, PauseAfterReadHeaderPersistence};

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let durable = Arc::new(InMemoryDurableInbox::new());
    let store = Arc::new(PauseAfterReadHeaderPersistence {
        inner: InMemorySessionPersistence::new(),
        target_session: "s-reclaim".into(),
        pause_remaining: AtomicUsize::new(0),
        paused_count: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            max_cached_slots: 4,
            slot_idle_ttl_secs: 0,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(OkModel),
    )
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-reclaim", "tenant-a", None, None, None)
        .await
        .unwrap();
    let old_slot_a = rt.actors.slot_for("s-reclaim").await;

    // Pause tenant-a's run_idle_wakeup_turn strictly AFTER exists_pre and BEFORE acquire_live_slot.
    store.pause_remaining.store(1, Ordering::SeqCst);
    let rt_bg = Arc::clone(&rt);
    let wake_task = tokio::spawn(async move {
        rt_bg
            .run_idle_wakeup_turn("s-reclaim", Some("tenant-a"), old_slot_a)
            .await;
    });
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    while store.paused_count.load(Ordering::SeqCst) < 1 {
        assert!(tokio::time::Instant::now() < dl);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // tenant-a deletes s-reclaim, tenant-b immediately reclaims s-reclaim and acquires live_slot_b.
    assert!(rt
        .delete_session_for_tenant("s-reclaim", "tenant-a")
        .await
        .unwrap());
    rt.create_session_header_if_absent_for_tenant("s-reclaim", "tenant-b", None, None, None)
        .await
        .unwrap();
    let live_slot_b = rt.actors.slot_for("s-reclaim").await;

    let stale_q = QueuedInput {
        message_id: "stale-a-1".into(),
        content: vec![ContentBlock::Text {
            text: "stale-a".into(),
        }],
        source: MessageSource::User,
    };
    let stale_entry = DurableInboxEntry::new(
        "s-reclaim",
        "tenant-a",
        true,
        None,
        InboxTarget::NextStep,
        stale_q.clone(),
        10,
    );
    durable.put(&stale_entry).await.unwrap();
    live_slot_b.inbox.push_with_durable_key(
        InboxTarget::NextStep,
        stale_q,
        Some("tenant-a".into()),
        Some(stale_entry.key.clone()),
    );

    release.notify_waiters();
    wake_task.await.unwrap();
    assert!(!live_slot_b.is_deleted());
    assert!(rt.actors.is_current_slot("s-reclaim", &live_slot_b).await);
    assert!(live_slot_b.inbox.is_empty());
    assert!(durable.is_empty());

    // Also exercise stale tenant-a flush_inbox_while_locked directly on live_slot_b.
    live_slot_b.inbox.push(
        InboxTarget::NextStep,
        QueuedInput {
            message_id: "stale-a-2".into(),
            content: vec![ContentBlock::Text {
                text: "stale-a-2".into(),
            }],
            source: MessageSource::User,
        },
        Some("tenant-a".into()),
    );
    {
        let _guard = SessionSlot::try_lock_slot(&live_slot_b).unwrap();
        assert!(rt
            .flush_inbox_while_locked(
                &live_slot_b,
                "s-reclaim",
                Some("tenant-a"),
                "tenant-a",
                None
            )
            .await
            .is_err());
    }
    assert!(!live_slot_b.is_deleted());
    assert!(rt.actors.is_current_slot("s-reclaim", &live_slot_b).await);
    assert!(live_slot_b.inbox.is_empty());

    rt.steer_message_for_tenant("s-reclaim", "tenant-b", "VALID_TENANT_B_STEER")
        .await
        .unwrap();
    drop(live_slot_b);
    let evs = store.load_events("s-reclaim").await.unwrap();
    let has_b = evs.iter().any(|e| {
        matches!(
            &e.payload,
            SessionEventPayload::InboxSpliced { inserted, .. }
                if inserted.iter().any(|q| q.content.iter().any(|b| matches!(
                    b,
                    ContentBlock::Text { text } if text == "VALID_TENANT_B_STEER"
                )))
        )
    });
    assert!(has_b, "tenant-b steer must persist cleanly on live slot");
}
