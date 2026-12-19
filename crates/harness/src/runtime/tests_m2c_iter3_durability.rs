//! Iteration 3 multi-threaded `SIGKILL` restart durability & crash-recovery tests
//! covering Gate 2 Challenger 1 Blocking Item (`C1 #1`) and open-turn crash recovery:
//! - Proof A: 12 simultaneous post-turn steers racing `run_idle_wakeup_turn` across 5 trials
//! - Proof B: 10 staggered idle steers (5ms apart) with 200ms LLM TTFT preserving FIFO order
//! - Mid-turn open-turn (`is_in_open_turn() == true`) crash recovery, checkpoint sync, and dedup
//! - Fail-closed purge for deleted, cross-tenant reclaimed, and recreated sessions

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agistack_adapters_mem::{InMemoryProjectionCheckpointStore, InMemorySessionPersistence};
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, InboxTarget, MessageSource, QueuedInput,
    SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionMetaUpdate,
    SessionPersistencePort, StopReason, TurnEndReason,
};
use agistack_core::ports::{CoreResult, ProjectionCheckpointPort};
use async_trait::async_trait;
use tokio::sync::Notify;

use crate::runtime::durable_inbox::{DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox};
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;

fn collect_steer_texts(events: &[SessionEventEnvelope]) -> Vec<String> {
    let mut out = Vec::new();
    for ev in events {
        if let SessionEventPayload::InboxSpliced { inserted, .. } = &ev.payload {
            for q in inserted {
                for b in &q.content {
                    if let ContentBlock::Text { text } = b {
                        out.push(text.clone());
                    }
                }
            }
        }
    }
    out
}

fn assert_contiguous_seqs(events: &[SessionEventEnvelope]) {
    for (idx, ev) in events.iter().enumerate() {
        assert_eq!(ev.seq, idx as u64, "non-contiguous seq at index {idx}");
    }
}

pub(super) struct OkModel;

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

pub(super) struct RecordingModel {
    pub seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl SurfaceModelPort for RecordingModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut g = self.seen.lock().unwrap();
        for m in messages {
            for b in &m.content {
                if let ContentBlock::Text { text } = b {
                    g.push(text.clone());
                }
            }
        }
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

/// Persistence wrapper that pauses selected `read_header` calls for a target session
/// using `tokio::sync::Notify` so TOCTOU races can be reproduced deterministically.
pub(super) struct PauseAfterReadHeaderPersistence {
    pub inner: InMemorySessionPersistence,
    pub target_session: String,
    pub pause_remaining: AtomicUsize,
    pub paused_count: AtomicUsize,
    pub entered: Arc<Notify>,
    pub release: Arc<Notify>,
}

#[async_trait]
impl SessionPersistencePort for PauseAfterReadHeaderPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.inner.append_events(session_id, events).await
    }
    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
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
        let res = self.inner.read_header(session_id).await;
        if session_id == self.target_session
            && self
                .pause_remaining
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                .is_ok()
        {
            // Tests may release all readers as soon as they observe this count.
            let resume = self.release.notified();
            self.paused_count.fetch_add(1, Ordering::SeqCst);
            self.entered.notify_waiters();
            resume.await;
        }
        res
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
    async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        self.inner.delete_session(session_id).await
    }
    async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.inner
            .delete_session_for_tenant(session_id, expected_tenant)
            .await
    }
}

async fn snapshot_crash_state(
    sid: &str,
    persistence: &InMemorySessionPersistence,
    durable: &InMemoryDurableInbox,
    checkpoints: Option<&InMemoryProjectionCheckpointStore>,
) -> (
    Arc<InMemorySessionPersistence>,
    Arc<InMemoryDurableInbox>,
    Arc<InMemoryProjectionCheckpointStore>,
    Vec<SessionEventEnvelope>,
) {
    let crashed_db = Arc::new(InMemorySessionPersistence::new());
    if let Some(hdr) = persistence.read_header(sid).await.unwrap() {
        crashed_db.write_header(&hdr).await.unwrap();
    }
    let raw_events = persistence.load_events(sid).await.unwrap();
    if !raw_events.is_empty() {
        crashed_db.append_events(sid, &raw_events).await.unwrap();
    }
    let crashed_wal = Arc::new(InMemoryDurableInbox::new());
    for entry in durable.list_all().await.unwrap() {
        crashed_wal.put(&entry).await.unwrap();
    }
    let crashed_cp = Arc::new(InMemoryProjectionCheckpointStore::new());
    if let Some(cps) = checkpoints {
        if let Some(cp) = cps.load_projection_checkpoint(sid).await.unwrap() {
            crashed_cp.save_projection_checkpoint(&cp).await.unwrap();
        }
    }
    (crashed_db, crashed_wal, crashed_cp, raw_events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proof_a_post_turn_12_steer_burst_survives_immediate_sigkill_across_5_multithread_trials() {
    struct BlockTurn2Model {
        calls: AtomicUsize,
        turn2_barrier: Arc<Notify>,
    }

    #[async_trait]
    impl SurfaceModelPort for BlockTurn2Model {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n >= 1 {
                // Hold Turn 2 (idle wakeup) open while steers arrive concurrently!
                let _ =
                    tokio::time::timeout(Duration::from_millis(250), self.turn2_barrier.notified())
                        .await;
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: format!("resp-{n}"),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    for trial in 0..5usize {
        let sid = format!("s-proof-a-{trial}");
        let persistence = Arc::new(InMemorySessionPersistence::new());
        let durable = Arc::new(InMemoryDurableInbox::new());
        let checkpoints = Arc::new(InMemoryProjectionCheckpointStore::new());
        let barrier = Arc::new(Notify::new());

        let rt1 = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::clone(&persistence) as Arc<dyn SessionPersistencePort>,
            Arc::new(BlockTurn2Model {
                calls: AtomicUsize::new(0),
                turn2_barrier: Arc::clone(&barrier),
            }),
        )
        .with_projection_checkpoints(Arc::clone(&checkpoints) as Arc<dyn ProjectionCheckpointPort>)
        .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
        .into_arc();

        rt1.create_session_header_if_absent_for_tenant(&sid, "default", None, None, None)
            .await
            .unwrap();
        rt1.send_message_with_attachments_for_tenant(&sid, "default", "turn-1", None, &[])
            .await
            .unwrap();

        // Fire 12 simultaneous post-turn steers racing `run_idle_wakeup_turn` on 4 worker threads.
        let mut handles = Vec::with_capacity(12);
        for i in 0..12usize {
            let rt_c = Arc::clone(&rt1);
            let s = sid.clone();
            handles.push(tokio::spawn(async move {
                let start = Instant::now();
                rt_c.steer_message_for_tenant(&s, "default", &format!("PA_{trial}_{i}"))
                    .await?;
                Ok::<Duration, agistack_core::ports::CoreError>(start.elapsed())
            }));
        }
        for (i, h) in handles.into_iter().enumerate() {
            let elapsed = h.await.unwrap().unwrap();
            assert!(
                elapsed < Duration::from_millis(300),
                "trial {trial} steer {i} took {:?} (>= 300ms)",
                elapsed
            );
        }

        // Simulated immediate SIGKILL: snapshot persistence & durable WAL BEFORE dropping rt1.
        let (persisted_snapshot, durable_snapshot, cp_snapshot, raw_events) =
            snapshot_crash_state(&sid, &persistence, &durable, Some(&checkpoints)).await;
        drop(rt1);

        // Fresh restarted host runtime on the exact crash-time storage snapshot!
        let seen = Arc::new(Mutex::new(Vec::new()));
        let rt2 = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::clone(&persisted_snapshot) as Arc<dyn SessionPersistencePort>,
            Arc::new(RecordingModel {
                seen: Arc::clone(&seen),
            }),
        )
        .with_projection_checkpoints(Arc::clone(&cp_snapshot) as Arc<dyn ProjectionCheckpointPort>)
        .with_durable_inbox(Arc::clone(&durable_snapshot) as Arc<dyn DurableInboxPort>)
        .into_arc();

        let _ = rt2.recover_durable_inbox().await.unwrap();
        let recovered_log = rt2.load_session(&sid).await.unwrap();
        assert_contiguous_seqs(recovered_log.events());

        let texts = collect_steer_texts(recovered_log.events());
        for i in 0..12usize {
            let needle = format!("PA_{trial}_{i}");
            let count = texts.iter().filter(|t| *t == &needle).count();
            assert_eq!(
                count, 1,
                "trial {trial}: steer {needle} expected exactly 1 occurrence, got {count}; all={texts:?}"
            );
        }

        // Idempotent second recovery: 0 new events, WAL empty.
        let prev_len = recovered_log.events().len();
        assert_eq!(rt2.recover_durable_inbox().await.unwrap(), 0);
        assert_eq!(
            rt2.load_session(&sid).await.unwrap().events().len(),
            prev_len
        );
        assert!(durable_snapshot.is_empty());

        // Subsequent Turn 3 delivers all unconsumed recovered steers to the LLM!
        rt2.send_message_with_attachments_for_tenant(&sid, "default", "turn-3-check", None, &[])
            .await
            .unwrap();
        let llm_seen = seen.lock().unwrap().clone();
        assert!(llm_seen.iter().any(|t| t == "turn-3-check"));
        // Every steer not already consumed before SIGKILL must be seen by Turn 3.
        let pre_consumed: Vec<String> = raw_events
            .iter()
            .filter_map(|e| match &e.payload {
                SessionEventPayload::UserMessage { content, .. } => Some(
                    content
                        .iter()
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
        for i in 0..12usize {
            let needle = format!("PA_{trial}_{i}");
            assert!(
                pre_consumed.contains(&needle) || llm_seen.contains(&needle),
                "trial {trial}: steer {needle} neither pre-consumed nor delivered to Turn 3"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proof_b_staggered_idle_10_steers_with_200ms_ttft_survive_immediate_sigkill_in_fifo_order()
{
    struct SlowTtftModel;
    #[async_trait]
    impl SurfaceModelPort for SlowTtftModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "slow-ttft".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let persistence = Arc::new(InMemorySessionPersistence::new());
    let durable = Arc::new(InMemoryDurableInbox::new());
    let rt1 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&persistence) as Arc<dyn SessionPersistencePort>,
        Arc::new(SlowTtftModel),
    )
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    rt1.create_session_header_if_absent_for_tenant("s-proof-b", "default", None, None, None)
        .await
        .unwrap();

    // Fire 10 steers staggered 5ms apart on an already-idle session with 200ms LLM TTFT.
    for i in 0..10usize {
        let start = Instant::now();
        rt1.steer_message_for_tenant("s-proof-b", "default", &format!("stag-{i}"))
            .await
            .unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "staggered steer {i} exceeded 300ms"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Immediate SIGKILL snapshot before background wakeup finishes its 200ms TTFT.
    let (crashed_db, crashed_wal, _, _) =
        snapshot_crash_state("s-proof-b", &persistence, &durable, None).await;
    drop(rt1);

    let rt2 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&crashed_db) as Arc<dyn SessionPersistencePort>,
        Arc::new(RecordingModel {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
    )
    .with_durable_inbox(Arc::clone(&crashed_wal) as Arc<dyn DurableInboxPort>)
    .into_arc();

    let _ = rt2.recover_durable_inbox().await.unwrap();
    let log = rt2.load_session("s-proof-b").await.unwrap();
    assert_contiguous_seqs(log.events());

    let texts = collect_steer_texts(log.events());
    let expected: Vec<String> = (0..10).map(|i| format!("stag-{i}")).collect();
    assert_eq!(
        texts, expected,
        "all 10 staggered steers must survive SIGKILL in exact FIFO order"
    );
    assert!(crashed_wal.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_turn_open_turn_crash_recovery_preserves_fifo_updates_checkpoints_and_deduplicates_unacked_commits(
) {
    struct FiveSecondBarrierModel {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        entered_flag: Arc<AtomicBool>,
    }

    #[async_trait]
    impl SurfaceModelPort for FiveSecondBarrierModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.entered_flag.store(true, Ordering::SeqCst);
            self.entered.notify_waiters();
            let _ = tokio::time::timeout(Duration::from_secs(5), self.release.notified()).await;
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "late-response".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_flag = Arc::new(AtomicBool::new(false));
    let persistence = Arc::new(InMemorySessionPersistence::new());
    let durable = Arc::new(InMemoryDurableInbox::new());
    let checkpoints = Arc::new(InMemoryProjectionCheckpointStore::new());

    let rt1 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&persistence) as Arc<dyn SessionPersistencePort>,
        Arc::new(FiveSecondBarrierModel {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            entered_flag: Arc::clone(&entered_flag),
        }),
    )
    .with_projection_checkpoints(Arc::clone(&checkpoints) as Arc<dyn ProjectionCheckpointPort>)
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    rt1.create_session_header_if_absent_for_tenant("s-mid-open", "default", None, None, None)
        .await
        .unwrap();

    let wait_entered = entered.notified();
    let rt1_turn = Arc::clone(&rt1);
    let _turn1 = tokio::spawn(async move {
        let _ = rt1_turn
            .send_message_with_attachments_for_tenant(
                "s-mid-open",
                "default",
                "LONG_PROMPT",
                None,
                &[],
            )
            .await;
    });
    if !entered_flag.load(Ordering::SeqCst) {
        tokio::time::timeout(Duration::from_secs(5), wait_entered)
            .await
            .expect("Turn 1 must enter 5s barrier");
    }

    // Wait until on_session_progress has persisted TurnStart + StepStart + UserMessage (open turn!).
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evs = persistence.load_events("s-mid-open").await.unwrap();
        let log =
            agistack_core::agent::session::SessionLog::from_events("s-mid-open", evs, 0).unwrap();
        if log.is_in_open_turn() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "Turn 1 never flushed open-turn prefix"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Fire 2 mid-turn steers during the 5s stream barrier: MUST return fast (< 300ms).
    for text in ["ALPHA", "BETA"] {
        let start = Instant::now();
        rt1.steer_message_for_tenant("s-mid-open", "default", text)
            .await
            .unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(300),
            "mid-turn steer {text} exceeded 300ms"
        );
    }

    // Snapshot crashed mid-turn state (session.is_in_open_turn() == true!) to simulate SIGKILL.
    let hdr = persistence
        .read_header("s-mid-open")
        .await
        .unwrap()
        .unwrap();
    let (crashed_db, crashed_wal, crashed_cp, pre_evs) =
        snapshot_crash_state("s-mid-open", &persistence, &durable, Some(&checkpoints)).await;
    let pre_log =
        agistack_core::agent::session::SessionLog::from_events("s-mid-open", pre_evs, 0).unwrap();
    assert!(
        pre_log.is_in_open_turn(),
        "crashed session MUST be mid-open-turn (TurnStart+StepStart without TurnEnd)"
    );
    assert_eq!(crashed_wal.len(), 2);
    drop(rt1);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let rt2 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&crashed_db) as Arc<dyn SessionPersistencePort>,
        Arc::new(RecordingModel {
            seen: Arc::clone(&seen),
        }),
    )
    .with_projection_checkpoints(Arc::clone(&crashed_cp) as Arc<dyn ProjectionCheckpointPort>)
    .with_durable_inbox(Arc::clone(&crashed_wal) as Arc<dyn DurableInboxPort>)
    .into_arc();

    // Recovery cleanly appends InboxSpliced { target: NextStep } onto open crashed turn & updates checkpoint!
    assert_eq!(rt2.recover_durable_inbox().await.unwrap(), 2);
    assert!(crashed_wal.is_empty());

    let log_after = rt2.load_session("s-mid-open").await.unwrap();
    assert_contiguous_seqs(log_after.events());
    assert!(log_after.is_in_open_turn());
    let recovered_texts: Vec<String> = collect_steer_texts(log_after.events())
        .into_iter()
        .filter(|t| t == "ALPHA" || t == "BETA")
        .collect();
    assert_eq!(recovered_texts, vec!["ALPHA", "BETA"]);

    let cp_after = crashed_cp
        .load_projection_checkpoint("s-mid-open")
        .await
        .unwrap()
        .expect("projection checkpoint must be updated during recovery");
    assert_eq!(
        cp_after.builtin.as_ref().unwrap().next_seq,
        log_after.events().len() as u64
    );
    let snap = rt2.snapshot("s-mid-open").await.unwrap();
    assert_eq!(snap.pending_inbox_next_step, 2);

    // Grab an unclaimed InboxSpliced message_id (ALPHA) AND an already-claimed UserMessage id (LONG_PROMPT).
    let alpha_id = log_after
        .iter_events()
        .find_map(|e| match &e.payload {
            SessionEventPayload::InboxSpliced { inserted, .. } => inserted
                .iter()
                .find(|q| {
                    q.content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Text { text } if text == "ALPHA"))
                })
                .map(|q| q.message_id.clone()),
            _ => None,
        })
        .unwrap();
    let claimed_user_id = log_after
        .iter_events()
        .find_map(|e| match &e.payload {
            SessionEventPayload::UserMessage { message_id, .. } => Some(message_id.clone()),
            _ => None,
        })
        .unwrap();

    // Re-insert both already-committed message_ids into WAL (simulating crash between commit & ack).
    for (dup_id, txt) in [(alpha_id, "ALPHA"), (claimed_user_id, "LONG_PROMPT")] {
        let dup = DurableInboxEntry::new(
            "s-mid-open",
            "default",
            true,
            Some(hdr.created_at_ms),
            InboxTarget::NextStep,
            QueuedInput {
                message_id: dup_id,
                content: vec![ContentBlock::Text { text: txt.into() }],
                source: MessageSource::User,
            },
            hdr.created_at_ms + 50,
        );
        crashed_wal.put(&dup).await.unwrap();
    }
    let len_before_dedup = log_after.events().len();
    assert_eq!(rt2.recover_durable_inbox().await.unwrap(), 0);
    assert_eq!(
        rt2.load_session("s-mid-open").await.unwrap().events().len(),
        len_before_dedup,
        "duplicate WAL rows (both unclaimed InboxSpliced & claimed UserMessage) must append 0 events"
    );
    assert!(crashed_wal.is_empty());

    // Subsequent Turn 2 cleanly claims and delivers ALPHA & BETA in FIFO order to the LLM!
    let turn2 = rt2
        .send_message_with_attachments_for_tenant("s-mid-open", "default", "FOLLOWUP", None, &[])
        .await
        .unwrap();
    assert_eq!(turn2.reason, TurnEndReason::Completed);
    let llm_seen = seen.lock().unwrap().clone();
    let pos_a = llm_seen.iter().position(|t| t == "ALPHA").unwrap();
    let pos_b = llm_seen.iter().position(|t| t == "BETA").unwrap();
    assert!(pos_a < pos_b, "ALPHA must precede BETA in FIFO order");
}

fn mk_test_header(session_id: &str, tenant_id: &str, created_at_ms: u64) -> SessionHeader {
    SessionHeader {
        visibility: Default::default(),
        session_id: session_id.into(),
        tenant_id: tenant_id.into(),
        format_version: 2,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: None,
        workspace_root: None,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms,
        updated_at_ms: created_at_ms,
    }
}

fn mk_wal_entry(
    sid: &str,
    tenant: &str,
    session_created_at_ms: Option<u64>,
    msg_id: &str,
    text: &str,
    created_at_ms: u64,
) -> DurableInboxEntry {
    DurableInboxEntry::new(
        sid,
        tenant,
        true,
        session_created_at_ms,
        InboxTarget::NextStep,
        QueuedInput {
            message_id: msg_id.into(),
            content: vec![ContentBlock::Text { text: text.into() }],
            source: MessageSource::User,
        },
        created_at_ms,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recover_durable_inbox_purges_deleted_reclaimed_and_recreated_sessions_fail_closed() {
    let persistence = Arc::new(InMemorySessionPersistence::new());
    let durable = Arc::new(InMemoryDurableInbox::new());

    // (a) Deleted session: no header, no events.
    durable
        .put(&mk_wal_entry(
            "s-deleted",
            "tenant-a",
            Some(1000),
            "m-del",
            "del",
            1001,
        ))
        .await
        .unwrap();

    // (b) Cross-tenant reclaimed session: now owned by tenant-b.
    persistence
        .write_header(&mk_test_header("s-reclaimed", "tenant-b", 2000))
        .await
        .unwrap();
    durable
        .put(&mk_wal_entry(
            "s-reclaimed",
            "tenant-a",
            Some(2000),
            "m-reclaim",
            "reclaim",
            2001,
        ))
        .await
        .unwrap();

    // (c) Same tenant recreated session with newer created_at_ms.
    persistence
        .write_header(&mk_test_header("s-recreated", "tenant-a", 5000))
        .await
        .unwrap();
    durable
        .put(&mk_wal_entry(
            "s-recreated",
            "tenant-a",
            Some(1000),
            "m-recreate",
            "recreate",
            1002,
        ))
        .await
        .unwrap();

    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&persistence) as Arc<dyn SessionPersistencePort>,
        Arc::new(OkModel),
    )
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    assert_eq!(rt.recover_durable_inbox().await.unwrap(), 0);
    assert!(durable.is_empty(), "all stale WAL entries must be purged");
    for sid in ["s-deleted", "s-reclaimed", "s-recreated"] {
        assert!(persistence.load_events(sid).await.unwrap().is_empty());
    }
}
