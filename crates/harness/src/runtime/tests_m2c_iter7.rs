//! Iteration 7 deterministic multi-threaded regression suite (`worker_threads = 4`):
//! 1. `G6-FIX-1` (`AV5-NEW-4` 4A/4B/4C): `(tree_gen, mutation_gen)` CAS + authoritative delete cleanup.
//! 2. `G6-FIX-2` (`R2-G6 #2`): Cross-tenant fencing on list/wait/cancel/depth/cancel-token/runner.
//! 3. `G6-FIX-3` (`R2-G6 #3`): `CompactionSeam` pre-progress journal flush reconciliation + drop guard.
//! 4. `G6-POLISH-4`: `SubagentMode::External` deleted before spawn fails fast (`provider_calls == 0`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, InboxTarget, MessageSource,
    QueuedInput, SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionPersistencePort,
    StopReason,
};
use agistack_core::agent::subagent::{SubagentCapabilities, SubagentMode, SubagentProvider};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::tests_m2c_iter5_support::{
    assert_evicts_to_zero, collect_spliced_texts, mk_reclaim_cfg,
};
use crate::runtime::durable_inbox::{DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox};
use crate::runtime::subagent_storage::WeakHarnessSubagentRunner;
use crate::session_actor::HarnessRuntime;
use crate::subagent_tools::{SubagentRunnerPort, SubagentSpawnRequest};

struct Iter7Store {
    inner: InMemorySessionPersistence,
    target: String,
    skip_reads: AtomicUsize,
    pause_before_read: AtomicUsize,
    pause_after_read: AtomicUsize,
    skip_appends: AtomicUsize,
    pause_append: AtomicUsize,
    fail_appends: AtomicUsize,
    paused_tx: watch::Sender<usize>,
    waiters: StdMutex<VecDeque<oneshot::Sender<()>>>,
}

impl Iter7Store {
    fn new(target: &str) -> Self {
        Self {
            inner: InMemorySessionPersistence::new(),
            target: target.into(),
            skip_reads: AtomicUsize::new(0),
            pause_before_read: AtomicUsize::new(0),
            pause_after_read: AtomicUsize::new(0),
            skip_appends: AtomicUsize::new(0),
            pause_append: AtomicUsize::new(0),
            fail_appends: AtomicUsize::new(0),
            paused_tx: watch::channel(0).0,
            waiters: StdMutex::new(VecDeque::new()),
        }
    }

    fn take(c: &AtomicUsize) -> bool {
        c.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
    }

    async fn park(&self) {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().push_back(tx);
        self.paused_tx.send_modify(|n| *n += 1);
        let _ = rx.await;
    }

    async fn wait_paused(&self, expected: usize, label: &str) {
        wait_n(&self.paused_tx, expected, label).await;
    }

    fn release_next(&self) {
        if let Some(tx) = self.waiters.lock().unwrap().pop_front() {
            let _ = tx.send(());
        }
    }

    fn release_all(&self) {
        let drained: Vec<_> = self.waiters.lock().unwrap().drain(..).collect();
        for tx in drained {
            let _ = tx.send(());
        }
    }

    async fn intercept_append(&self, sid: &str) -> CoreResult<()> {
        if sid != self.target || Self::take(&self.skip_appends) {
            return Ok(());
        }
        if Self::take(&self.pause_append) {
            self.park().await;
        }
        if Self::take(&self.fail_appends) {
            return Err(CoreError::Storage("injected compaction append blip".into()));
        }
        Ok(())
    }
}

#[async_trait]
impl SessionPersistencePort for Iter7Store {
    async fn append_events(&self, s: &str, e: &[SessionEventEnvelope]) -> CoreResult<()> {
        self.intercept_append(s).await?;
        self.inner.append_events(s, e).await
    }
    async fn append_events_for_tenant(
        &self,
        s: &str,
        t: &str,
        e: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.intercept_append(s).await?;
        self.inner.append_events_for_tenant(s, t, e).await
    }
    async fn load_events(&self, s: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(s).await
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.inner.list_session_ids().await
    }
    async fn write_header(&self, h: &SessionHeader) -> CoreResult<()> {
        self.inner.write_header(h).await
    }
    async fn create_header_if_absent(&self, h: &SessionHeader) -> CoreResult<bool> {
        self.inner.create_header_if_absent(h).await
    }
    async fn read_header(&self, s: &str) -> CoreResult<Option<SessionHeader>> {
        let hit = s == self.target;
        if hit && Self::take(&self.skip_reads) {
            return self.inner.read_header(s).await;
        }
        if hit && Self::take(&self.pause_before_read) {
            self.park().await;
        }
        let res = self.inner.read_header(s).await;
        if hit && Self::take(&self.pause_after_read) {
            self.park().await;
        }
        res
    }
    async fn update_session_meta(
        &self,
        s: &str,
        u: &SessionMetaUpdate,
        ms: u64,
    ) -> CoreResult<bool> {
        self.inner.update_session_meta(s, u, ms).await
    }
    async fn delete_session(&self, s: &str) -> CoreResult<bool> {
        self.inner.delete_session(s).await
    }
    async fn delete_session_for_tenant(&self, s: &str, e: &str) -> CoreResult<bool> {
        self.inner.delete_session_for_tenant(s, e).await
    }
}

async fn await_cancel(cancel: Option<&LoopCancellation>) {
    let tok = CancellationToken::new();
    let _g = cancel.map(|c| {
        let t = tok.clone();
        c.on_cancel_guard(move || t.cancel())
    });
    if !tok.is_cancelled() {
        tok.cancelled().await;
    }
}

fn msg_has(msgs: &[DerivedModelMessage], needle: &str) -> bool {
    msgs.iter().any(|m| {
        m.content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text } if text.contains(needle)))
    })
}

fn text_out(text: &str) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![ContentBlock::Text { text: text.into() }],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::EndTurn),
        resolved_route: None,
    }
}

async fn wait_n(tx: &watch::Sender<usize>, n: usize, label: &str) {
    let mut rx = tx.subscribe();
    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&v| v >= n))
        .await
        .unwrap_or_else(|_| panic!("{label} timed out"))
        .expect("watch closed");
}

fn spawn_req(sid: &str, prompt: &str, wait: bool) -> SubagentSpawnRequest {
    let mut r = SubagentSpawnRequest::simple(sid, prompt, None, 1);
    r.wait = wait;
    r
}

async fn create_hdr(rt: &HarnessRuntime, sid: &str, tenant: &str) {
    assert!(rt
        .create_session_header_if_absent_for_tenant(sid, tenant, None, None, None)
        .await
        .unwrap());
}

struct Iter7Model {
    target_prompt: &'static str,
    target_output: &'static str,
    parent_prompt: Option<&'static str>,
    cancel_prompt: Option<&'static str>,
    default_reply: String,
    calls: AtomicUsize,
    entered: watch::Sender<usize>,
    release: watch::Sender<u64>,
    cancelled: AtomicBool,
    parent_entered: watch::Sender<usize>,
    parent_release: watch::Sender<u64>,
    cancel_entered: watch::Sender<usize>,
    cancel_hit: AtomicBool,
}

impl Iter7Model {
    fn new(target_prompt: &'static str, target_output: &'static str) -> Self {
        Self {
            target_prompt,
            target_output,
            parent_prompt: None,
            cancel_prompt: None,
            default_reply: "ok".into(),
            calls: AtomicUsize::new(0),
            entered: watch::channel(0).0,
            release: watch::channel(0).0,
            cancelled: AtomicBool::new(false),
            parent_entered: watch::channel(0).0,
            parent_release: watch::channel(0).0,
            cancel_entered: watch::channel(0).0,
            cancel_hit: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for Iter7Model {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(text_out(&self.default_reply))
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(pp) = self.parent_prompt.filter(|p| msg_has(req.messages, p)) {
            let _ = pp;
            let (gen, mut rx) = (
                *self.parent_release.borrow(),
                self.parent_release.subscribe(),
            );
            self.parent_entered.send_modify(|n| *n += 1);
            tokio::select! {
                biased;
                _ = await_cancel(cancel) => return Err(CoreError::Cancelled("parent".into())),
                _ = rx.wait_for(|&v| v > gen) => return Ok(text_out("parent-done")),
            }
        }
        if self.cancel_prompt.is_some_and(|p| msg_has(req.messages, p)) {
            struct OnDrop<'a>(&'a LoopCancellation, &'a AtomicBool);
            impl Drop for OnDrop<'_> {
                fn drop(&mut self) {
                    self.1.store(self.0.is_cancelled(), Ordering::SeqCst);
                }
            }
            let _release = OnDrop(cancel.expect("subagent cancellation"), &self.cancel_hit);
            self.cancel_entered.send_modify(|n| *n += 1);
            await_cancel(cancel).await;
            return Err(CoreError::Cancelled("cancel-only".into()));
        }
        if !self.target_prompt.is_empty() && msg_has(req.messages, self.target_prompt) {
            let (gen, mut rx) = (*self.release.borrow(), self.release.subscribe());
            self.entered.send_modify(|n| *n += 1);
            tokio::select! {
                biased;
                _ = await_cancel(cancel) => {
                    self.cancelled.store(true, Ordering::SeqCst);
                    return Err(CoreError::Cancelled("target".into()));
                }
                _ = rx.wait_for(|&v| v > gen) => return Ok(text_out(self.target_output)),
            }
        }
        Ok(text_out(&self.default_reply))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn av5_new_4_toctou_aba_ghost_eviction_and_authoritative_delete_cleanup() {
    for (case, third_tenant) in [(0, "tenant-c"), (1, "tenant-a"), (2, "tenant-a")] {
        for round in 0..5usize {
            let sid = format!("s-i7-av5-4-{case}-{round}");
            let store = Arc::new(Iter7Store::new(&sid));
            let model = Arc::new(Iter7Model::new("PROMPT_C", "TENANT_C_OUTPUT"));
            let rt = HarnessRuntime::new(
                mk_reclaim_cfg(),
                Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
                Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
            )
            .into_arc();

            create_hdr(&rt, &sid, "tenant-a").await;
            store.pause_after_read.store(1, Ordering::SeqCst);
            let (rt_a, sid_a) = (Arc::clone(&rt), sid.clone());
            let stale_a = tokio::spawn(async move {
                rt_a.spawn_subagent_managed(spawn_req(&sid_a, "PROMPT_A", false), Some("tenant-a"))
                    .await
            });
            store.wait_paused(1, "stale_a read #1").await;

            assert!(rt
                .delete_session_for_tenant(&sid, "tenant-a")
                .await
                .unwrap());
            create_hdr(&rt, &sid, "tenant-b").await;

            store.skip_reads.store(1, Ordering::SeqCst);
            store.pause_before_read.store(1, Ordering::SeqCst);
            store.release_next();
            store.wait_paused(2, "stale_a read #3").await;

            store.skip_reads.store(2, Ordering::SeqCst);
            store.pause_after_read.store(1, Ordering::SeqCst);
            let (rt_b, sid_b) = (Arc::clone(&rt), sid.clone());
            let stale_b = tokio::spawn(async move {
                rt_b.spawn_subagent_managed(spawn_req(&sid_b, "PROMPT_B", false), Some("tenant-b"))
                    .await
            });
            store.wait_paused(3, "stale_b read #3").await;

            let stale_a = if case == 1 {
                store.release_next();
                assert!(stale_a.await.unwrap().is_err());
                None
            } else {
                Some(stale_a)
            };

            assert!(rt
                .delete_session_for_tenant(&sid, "tenant-b")
                .await
                .unwrap());
            create_hdr(&rt, &sid, third_tenant).await;
            let out_c = rt
                .spawn_subagent_managed(spawn_req(&sid, "PROMPT_C", false), Some(third_tenant))
                .await
                .unwrap();
            wait_n(&model.entered, 1, "sub-C entered").await;
            assert_eq!(
                rt.list_subagents_for_tenant(&sid, Some(third_tenant)).len(),
                1
            );

            let (rt_w, sid_w, cid_w) = (Arc::clone(&rt), sid.clone(), out_c.child_session_id);
            let third = third_tenant.to_string();
            let live_wait = tokio::spawn(async move {
                rt_w.wait_subagent_for_tenant(&sid_w, &cid_w, None, Some(&third))
                    .await
            });

            store.release_all();
            assert!(stale_b.await.unwrap().is_err());
            if let Some(sa) = stale_a {
                assert!(sa.await.unwrap().is_err());
            }
            assert!(!model.cancelled.load(Ordering::SeqCst));
            assert_eq!(
                rt.list_subagents_for_tenant(&sid, Some(third_tenant)).len(),
                1
            );

            model.release.send_modify(|g| *g += 1);
            let settled = tokio::time::timeout(Duration::from_secs(5), live_wait)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!settled.failed && settled.summary == "TENANT_C_OUTPUT");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_g6_2_cross_tenant_subagent_list_wait_cancel_depth_and_runner_fenced() {
    let sid = "s-i7-r2-g6-2";
    let mut m = Iter7Model::new("PROMPT_B", "TENANT_B_SECRET");
    m.parent_prompt = Some("PARENT_TURN_B");
    m.cancel_prompt = Some("PROMPT_B_CANCEL");
    let model = Arc::new(m);
    let rt = HarnessRuntime::new(
        mk_reclaim_cfg(),
        Arc::new(InMemorySessionPersistence::new()),
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .into_arc();

    create_hdr(&rt, sid, "tenant-a").await;
    assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
    create_hdr(&rt, sid, "tenant-b").await;

    let rt_p = Arc::clone(&rt);
    let parent_turn = tokio::spawn(async move {
        rt_p.send_message_with_attachments_for_tenant(sid, "tenant-b", "PARENT_TURN_B", None, &[])
            .await
    });
    wait_n(&model.parent_entered, 1, "parent entered").await;

    let out_b = rt
        .spawn_subagent_managed(spawn_req(sid, "PROMPT_B", false), Some(" tenant-b "))
        .await
        .unwrap();
    wait_n(&model.entered, 1, "sub-B entered").await;
    let out_b2 = rt
        .spawn_subagent_managed(spawn_req(sid, "PROMPT_B_CANCEL", false), Some("tenant-b"))
        .await
        .unwrap();
    wait_n(&model.cancel_entered, 1, "sub-B2 entered").await;

    assert!(rt
        .list_subagents_for_tenant(sid, Some("tenant-a"))
        .is_empty());
    assert_eq!(
        rt.subagent_depth_for_tenant(&out_b.child_session_id, Some("tenant-a")),
        0
    );
    assert!(rt
        .active_cancel_token_for_tenant(sid, "tenant-a")
        .await
        .is_none());
    assert!(rt
        .wait_subagent_for_tenant(sid, &out_b.path, None, Some("tenant-a"))
        .await
        .unwrap_err()
        .to_string()
        .contains("tenant ownership changed"));
    assert!(rt
        .cancel_subagent_for_tenant(sid, &out_b.path, Some("tenant-a"))
        .await
        .unwrap_err()
        .to_string()
        .contains("tenant ownership changed"));

    let runner_a = WeakHarnessSubagentRunner {
        runtime: Arc::downgrade(&rt),
        expected_tenant: Some("tenant-a".into()),
    };
    assert!(runner_a.list_children(sid).await.unwrap().is_empty());
    assert!(runner_a.wait_child(sid, &out_b.path, None).await.is_err());
    assert!(runner_a.cancel_child(sid, &out_b.path).await.is_err());
    assert!(!model.cancelled.load(Ordering::SeqCst));

    assert_eq!(
        rt.list_subagents_for_tenant(sid, Some(" tenant-b ")).len(),
        2
    );
    assert_eq!(
        rt.subagent_depth_for_tenant(&out_b.child_session_id, Some(" tenant-b ")),
        1
    );
    assert!(rt
        .active_cancel_token_for_tenant(sid, " tenant-b ")
        .await
        .is_some());

    let runner_b = WeakHarnessSubagentRunner {
        runtime: Arc::downgrade(&rt),
        expected_tenant: Some(" tenant-b ".into()),
    };
    assert_eq!(runner_b.list_children(sid).await.unwrap().len(), 2);
    assert_eq!(
        runner_b.cancel_child(sid, &out_b2.path).await.unwrap(),
        vec![out_b2.child_session_id.clone()]
    );
    assert!(
        rt.wait_subagent_for_tenant(sid, &out_b2.path, None, Some(" tenant-b "))
            .await
            .unwrap()
            .failed
    );
    assert!(model.cancel_hit.load(Ordering::SeqCst));

    model.release.send_modify(|g| *g += 1);
    let settled = runner_b.wait_child(sid, &out_b.path, None).await.unwrap();
    assert!(!settled.failed && settled.summary == "TENANT_B_SECRET");
    model.parent_release.send_modify(|g| *g += 1);
    parent_turn.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn r2_g6_3_compaction_seam_pre_progress_flush_no_duplicate_inbox_spliced() {
    for with_wal in [false, true] {
        let sid = if with_wal {
            "s-i7-cmp-wal"
        } else {
            "s-i7-cmp-mem"
        };
        let store = Arc::new(Iter7Store::new(sid));
        let mut m = Iter7Model::new("", "");
        m.default_reply = "assistant reply padding text ".repeat(8);
        let model = Arc::new(m);
        let wal = with_wal.then(|| Arc::new(InMemoryDurableInbox::new()));
        let mut cfg = mk_reclaim_cfg();
        cfg.compaction = CompactionPolicy {
            max_context_tokens: 200,
            pressure_threshold_tokens: 40,
            target_tokens: 20,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 1024,
            ..CompactionPolicy::default()
        };
        let mut builder = HarnessRuntime::new(
            cfg,
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
        );
        if let Some(ref w) = wal {
            builder = builder.with_durable_inbox(Arc::clone(w) as Arc<dyn DurableInboxPort>);
        }
        let rt = builder.into_arc();
        create_hdr(&rt, sid, "tenant-a").await;

        for i in 0..3 {
            let prompt = format!("seed turn {i} {}", "payload ".repeat(20));
            rt.send_message_with_attachments_for_tenant(sid, "tenant-a", &prompt, None, &[])
                .await
                .unwrap();
        }
        let calls_after_seed = model.calls.load(Ordering::SeqCst);

        let slot = rt.slot_for(sid).await;
        let q_p1 = QueuedInput {
            message_id: "m-cmp-p1".into(),
            content: vec![ContentBlock::Text {
                text: "COMPACTION_STEER_P1".into(),
            }],
            source: MessageSource::User,
        };
        let wal_key = if let Some(ref w) = wal {
            let entry = DurableInboxEntry::new(
                sid,
                "tenant-a",
                true,
                None,
                InboxTarget::NextStep,
                q_p1.clone(),
                100,
            );
            let k = entry.key.clone();
            w.put(&entry).await.unwrap();
            Some(k)
        } else {
            None
        };
        let p1_seq = slot.inbox.push_with_durable_key(
            InboxTarget::NextStep,
            q_p1,
            Some("tenant-a".into()),
            wal_key,
        );

        store.skip_appends.store(1, Ordering::SeqCst);
        store.fail_appends.store(2, Ordering::SeqCst);
        assert!(rt
            .send_message_with_attachments_for_tenant(sid, "tenant-a", "TRIGGER_CMP", None, &[])
            .await
            .is_err());

        let events = store.load_events(sid).await.unwrap();
        assert_eq!(
            collect_spliced_texts(&events)
                .into_iter()
                .filter(|t| t == "COMPACTION_STEER_P1")
                .count(),
            1
        );
        assert!(slot
            .inbox
            .is_seq_committed_for_lane("tenant-a", InboxTarget::NextStep, p1_seq));
        assert!(slot.inbox.is_empty() && !slot.wakeup_scheduled.load(Ordering::SeqCst));
        assert_eq!(model.calls.load(Ordering::SeqCst), calls_after_seed);
        if let Some(ref w) = wal {
            assert!(w.is_empty());
        }

        let q_p2 = QueuedInput {
            message_id: "m-cmp-p2".into(),
            content: vec![ContentBlock::Text {
                text: "COMPACTION_DROP_P2".into(),
            }],
            source: MessageSource::User,
        };
        let _ = slot
            .inbox
            .push(InboxTarget::NextStep, q_p2, Some("tenant-a".into()));
        store.skip_appends.store(1, Ordering::SeqCst);
        store.pause_append.store(1, Ordering::SeqCst);
        let (rt_ab, sid_ab) = (Arc::clone(&rt), sid.to_string());
        let abort_task = tokio::spawn(async move {
            let _ = rt_ab
                .send_message_with_attachments_for_tenant(
                    &sid_ab,
                    "tenant-a",
                    "TRIGGER_DROP",
                    None,
                    &[],
                )
                .await;
        });
        store.wait_paused(1, "paused at CompactionStart").await;
        abort_task.abort();
        let _ = abort_task.await;
        assert!(slot.inbox.is_empty());
        let events2 = store.load_events(sid).await.unwrap();
        assert_eq!(
            collect_spliced_texts(&events2)
                .into_iter()
                .filter(|t| t == "COMPACTION_DROP_P2")
                .count(),
            1
        );
        drop(slot);
        assert_evicts_to_zero(&rt, sid).await;
    }
}

struct CountingExternalProvider(Arc<AtomicUsize>);

#[async_trait]
impl SubagentProvider for CountingExternalProvider {
    fn provider_name(&self) -> &str {
        "counting-ext"
    }
    async fn run_external(
        &self,
        _child_session_id: &str,
        _prompt: &[ContentBlock],
        _capabilities: &SubagentCapabilities,
    ) -> CoreResult<(String, String)> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(("ext-out".into(), "completed".into()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c2_g6_polish_external_subagent_deleted_before_spawn_fails_fast() {
    let sid = "s-i7-ext-del";
    let store = Arc::new(Iter7Store::new(sid));
    let rt = HarnessRuntime::new(
        mk_reclaim_cfg(),
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(Iter7Model::new("", "")) as Arc<dyn SurfaceModelPort>,
    )
    .into_arc();
    let provider_calls = Arc::new(AtomicUsize::new(0));
    rt.register_subagent_provider(Arc::new(CountingExternalProvider(Arc::clone(
        &provider_calls,
    ))));

    create_hdr(&rt, sid, "tenant-a").await;
    store.skip_reads.store(2, Ordering::SeqCst);
    store.pause_after_read.store(1, Ordering::SeqCst);

    let mut req = spawn_req(sid, "EXT_WORK", false);
    req.mode = SubagentMode::External;
    req.external_backend = Some("counting-ext".into());

    let rt_s = Arc::clone(&rt);
    let spawn_task =
        tokio::spawn(async move { rt_s.spawn_subagent_managed(req, Some("tenant-a")).await });
    store
        .wait_paused(1, "external verify_session_tenant read #3")
        .await;

    assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
    store.release_all();

    let err = tokio::time::timeout(Duration::from_secs(5), spawn_task)
        .await
        .unwrap()
        .unwrap()
        .expect_err("deleted External spawn must fail fast");
    assert!(err.to_string().contains("was deleted"));
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    assert!(rt
        .list_subagents_for_tenant(sid, Some("tenant-a"))
        .is_empty());
}
