//! Iteration 6 deterministic multi-threaded regression suite covering all 6
//! Gate 5 Challenger 2 vectors (`worker_threads = 4`): `AV5-NEW-1`/`1B`,
//! `AV5-NEW-2`/`2B`, `AV5-NEW-3` (both directions), and `AV2-NEW-1` (mid/pre
//! PG & SQLite, combined FIFO + `discard_ready`, and persistent `Err`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, InboxTarget, MessageSource,
    QueuedInput, SessionEventEnvelope, SessionHeader, SessionMetaUpdate, SessionPersistencePort,
    StopReason,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::tests_m2c_iter5_support::{
    assert_evicts_to_zero, collect_spliced_texts, mk_reclaim_cfg, wait_for_inbox_seqs,
    GatedEchoTool, GatedStepModel, Iter5Persistence,
};
use crate::runtime::actor_registry::SessionSlot;
use crate::runtime::durable_inbox::{DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox};
use crate::session_actor::HarnessRuntime;
use crate::subagent_tools::SubagentSpawnRequest;

struct ReadBarrierStore {
    inner: InMemorySessionPersistence,
    target: String,
    skip_reads: AtomicUsize,
    pause_after: AtomicUsize,
    pause_before: AtomicUsize,
    paused_tx: watch::Sender<usize>,
    release_tx: watch::Sender<u64>,
}

impl ReadBarrierStore {
    fn new(target: &str) -> Self {
        Self {
            inner: InMemorySessionPersistence::new(),
            target: target.into(),
            skip_reads: AtomicUsize::new(0),
            pause_after: AtomicUsize::new(0),
            pause_before: AtomicUsize::new(0),
            paused_tx: watch::channel(0).0,
            release_tx: watch::channel(0).0,
        }
    }

    fn take(c: &AtomicUsize) -> bool {
        c.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
    }

    async fn park(&self) {
        let (gen, mut rx) = (*self.release_tx.borrow(), self.release_tx.subscribe());
        self.paused_tx.send_modify(|n| *n += 1);
        let _ = rx.wait_for(|&v| v > gen).await;
    }
}

#[async_trait]
impl SessionPersistencePort for ReadBarrierStore {
    async fn append_events(&self, s: &str, e: &[SessionEventEnvelope]) -> CoreResult<()> {
        self.inner.append_events(s, e).await
    }
    async fn append_events_for_tenant(
        &self,
        s: &str,
        t: &str,
        e: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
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
        if hit && Self::take(&self.pause_before) {
            self.park().await;
        }
        let res = self.inner.read_header(s).await;
        if hit && Self::take(&self.pause_after) {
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

struct DualTenantModel {
    partial_a: Option<&'static str>,
    out_a: &'static str,
    out_b: &'static str,
    a_entered: watch::Sender<usize>,
    a_release: watch::Sender<u64>,
    a_done: watch::Sender<usize>,
    b_entered: watch::Sender<usize>,
    b_release: watch::Sender<u64>,
    b_cancelled: AtomicBool,
}

impl DualTenantModel {
    fn new(partial_a: Option<&'static str>, out_a: &'static str, out_b: &'static str) -> Self {
        Self {
            partial_a,
            out_a,
            out_b,
            a_entered: watch::channel(0).0,
            a_release: watch::channel(0).0,
            a_done: watch::channel(0).0,
            b_entered: watch::channel(0).0,
            b_release: watch::channel(0).0,
            b_cancelled: AtomicBool::new(false),
        }
    }

    fn has(msgs: &[DerivedModelMessage], needle: &str) -> bool {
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

#[async_trait]
impl SurfaceModelPort for DualTenantModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        _m: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(Self::text_out("ok"))
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if Self::has(req.messages, "PROMPT_A") {
            // The driver drops cancelled generation futures even for a provider
            // that never polls its token. Observe actual release in both cases.
            struct Finished<'a>(&'a watch::Sender<usize>);
            impl Drop for Finished<'_> {
                fn drop(&mut self) {
                    self.0.send_modify(|n| *n += 1);
                }
            }
            let _finished = Finished(&self.a_done);
            let (gen, mut rx) = (*self.a_release.borrow(), self.a_release.subscribe());
            if let Some(partial) = self.partial_a {
                on_frame(CompactStreamFrame::TextDelta {
                    text: partial.into(),
                });
                self.a_entered.send_modify(|n| *n += 1);
                await_cancel(cancel).await;
                let _ = rx.wait_for(|&v| v > gen).await;
                return Err(CoreError::Cancelled("sub-A streaming cancelled".into()));
            }
            self.a_entered.send_modify(|n| *n += 1);
            let _ = rx.wait_for(|&v| v > gen).await;
            return Ok(Self::text_out(self.out_a));
        }
        if Self::has(req.messages, "PROMPT_B") {
            let (gen, mut rx) = (*self.b_release.borrow(), self.b_release.subscribe());
            self.b_entered.send_modify(|n| *n += 1);
            tokio::select! {
                biased;
                _ = await_cancel(cancel) => {
                    self.b_cancelled.store(true, Ordering::SeqCst);
                    return Err(CoreError::Cancelled("sub-B cancelled".into()));
                }
                _ = rx.wait_for(|&v| v > gen) => {}
            }
            return Ok(Self::text_out(self.out_b));
        }
        Ok(Self::text_out("ok"))
    }
}

async fn wait_n(tx: &watch::Sender<usize>, n: usize, label: &str) {
    let mut rx = tx.subscribe();
    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&v| v >= n))
        .await
        .unwrap_or_else(|_| panic!("{label} timed out"))
        .expect("watch closed");
}

fn req(sid: &str, prompt: &str, wait: bool) -> SubagentSpawnRequest {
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

async fn reclaim_b(rt: &HarnessRuntime, sid: &str) {
    assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
    create_hdr(rt, sid, "tenant-b").await;
}

async fn push_wal(
    slot: &SessionSlot,
    durable: &InMemoryDurableInbox,
    sid: &str,
    target: InboxTarget,
    id: &str,
    text: &str,
) -> (u64, String) {
    let q = QueuedInput {
        message_id: id.into(),
        content: vec![ContentBlock::Text { text: text.into() }],
        source: MessageSource::User,
    };
    let wal = DurableInboxEntry::new(sid, "default", true, None, target, q.clone(), 10);
    durable.put(&wal).await.unwrap();
    let seq =
        slot.inbox
            .push_with_durable_key(target, q, Some("default".into()), Some(wal.key.clone()));
    (seq, wal.key)
}

fn spawn_go(
    rt: &Arc<HarnessRuntime>,
    sid: &'static str,
) -> tokio::task::JoinHandle<CoreResult<agistack_core::agent::loop_driver::LoopTurnResult>> {
    let rt = Arc::clone(rt);
    tokio::spawn(async move {
        rt.send_message_with_attachments_for_tenant(sid, "default", "go", None, &[])
            .await
    })
}

fn mk_av2_rt(
    store: &Arc<Iter5Persistence>,
    model: Arc<dyn SurfaceModelPort>,
    echo: Option<&Arc<GatedEchoTool>>,
    durable: Option<&Arc<InMemoryDurableInbox>>,
) -> Arc<HarnessRuntime> {
    let mut rt = HarnessRuntime::new(mk_reclaim_cfg(), Arc::clone(store) as _, model);
    if let Some(e) = echo {
        rt = rt.with_tool_provider(Arc::clone(e) as Arc<dyn ToolHost>);
    }
    if let Some(d) = durable {
        rt = rt.with_durable_inbox(Arc::clone(d) as Arc<dyn DurableInboxPort>);
    }
    rt.into_arc()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_tenant_subagent_exfil_and_streaming_partial_isolated_on_reclaim() {
    for (streaming, secret, expected_b) in [
        (false, "TENANT_A_CONFIDENTIAL_SECRET_999", "TENANT_B_LEGIT"),
        (true, "TENANT_A_STREAMED_PARTIAL_SECRET", "TENANT_B_STREAM"),
    ] {
        for iter in 0..5usize {
            let sid = format!("s-av5-1-{streaming}-{iter}");
            let store = Arc::new(InMemorySessionPersistence::new());
            let model = Arc::new(DualTenantModel::new(
                streaming.then_some(secret),
                secret,
                expected_b,
            ));
            let rt = HarnessRuntime::new(
                mk_reclaim_cfg(),
                Arc::clone(&store) as _,
                Arc::clone(&model) as _,
            )
            .into_arc();
            create_hdr(&rt, &sid, "tenant-a").await;
            rt.spawn_subagent_managed(req(&sid, "PROMPT_A", false), Some("tenant-a"))
                .await
                .unwrap();
            wait_n(&model.a_entered, 1, &sid).await;
            reclaim_b(&rt, &sid).await;

            if !streaming {
                let (rt_c, sid_c) = (Arc::clone(&rt), sid.clone());
                let b_spawn = tokio::spawn(async move {
                    rt_c.spawn_subagent_managed(req(&sid_c, "PROMPT_B", true), Some("tenant-b"))
                        .await
                });
                wait_n(&model.b_entered, 1, &sid).await;
                model.a_release.send_modify(|g| *g += 1);
                wait_n(&model.a_done, 1, &sid).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                assert!(!b_spawn.is_finished(), "{sid}: premature settle");
                model.b_release.send_modify(|g| *g += 1);
                let out = tokio::time::timeout(Duration::from_secs(5), b_spawn)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (
                        out.status.as_str(),
                        out.reason.as_str(),
                        out.final_text.as_deref()
                    ),
                    ("settled", "completed", Some(expected_b))
                );
            } else {
                let out_b = rt
                    .spawn_subagent_managed(req(&sid, "PROMPT_B", false), Some("tenant-b"))
                    .await
                    .unwrap();
                wait_n(&model.b_entered, 1, &sid).await;
                let (rt_c, sid_c, cid) = (Arc::clone(&rt), sid.clone(), out_b.child_session_id);
                let b_wait =
                    tokio::spawn(async move { rt_c.wait_subagent(&sid_c, &cid, None).await });
                model.a_release.send_modify(|g| *g += 1);
                wait_n(&model.a_done, 1, &sid).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                assert!(!b_wait.is_finished(), "{sid}: premature wake");
                model.b_release.send_modify(|g| *g += 1);
                let ev = tokio::time::timeout(Duration::from_secs(5), b_wait)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert!(!ev.failed && ev.stop_reason == "completed" && ev.summary == expected_b);
            }
            let texts = collect_spliced_texts(&store.load_events(&sid).await.unwrap());
            assert!(texts.iter().any(|t| t == expected_b));
            assert!(!texts.iter().any(|t| t.contains(secret)));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_cancel_and_delete_for_tenant_never_kill_reclaimed_subagent() {
    for (via_delete, sid) in [(false, "s-av5-2"), (true, "s-av5-2b")] {
        let store = Arc::new(ReadBarrierStore::new(sid));
        let model = Arc::new(DualTenantModel::new(None, "A", "TENANT_B_ALIVE"));
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as _,
            Arc::clone(&model) as _,
        )
        .into_arc();
        create_hdr(&rt, sid, "tenant-a").await;
        let lock_guard = via_delete.then(|| store.skip_reads.store(2, Ordering::SeqCst));
        let guard = if lock_guard.is_some() {
            Some(rt.session_turn_lock(sid).await)
        } else {
            None
        };
        store.pause_after.store(1, Ordering::SeqCst);
        let rt_c = Arc::clone(&rt);
        let stale_op = tokio::spawn(async move {
            if via_delete {
                rt_c.delete_session_for_tenant(sid, "tenant-a")
                    .await
                    .unwrap()
            } else {
                rt_c.cancel_session_for_tenant(sid, "tenant-a").await
            }
        });
        wait_n(&store.paused_tx, 1, sid).await;
        drop(guard);

        reclaim_b(&rt, sid).await;
        let out_b = rt
            .spawn_subagent_managed(req(sid, "PROMPT_B", false), Some("tenant-b"))
            .await
            .unwrap();
        wait_n(&model.b_entered, 1, sid).await;
        store.release_tx.send_modify(|g| *g += 1);
        assert!(!tokio::time::timeout(Duration::from_secs(5), stale_op)
            .await
            .unwrap()
            .unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!model.b_cancelled.load(Ordering::SeqCst));
        model.b_release.send_modify(|g| *g += 1);
        let ev = rt
            .wait_subagent(sid, &out_b.child_session_id, None)
            .await
            .unwrap();
        assert!(!ev.failed && ev.stop_reason == "completed" && ev.summary == "TENANT_B_ALIVE");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_subagent_rollback_and_spawn_race_never_corrupt_reclaimed_tree() {
    for (ghost_first, sid) in [(false, "s-av5-3a"), (true, "s-av5-3b")] {
        let store = Arc::new(ReadBarrierStore::new(sid));
        let model = Arc::new(DualTenantModel::new(None, "A", "TENANT_B_INTACT"));
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as _,
            Arc::clone(&model) as _,
        )
        .into_arc();
        create_hdr(&rt, sid, "tenant-a").await;
        store.pause_after.store(1, Ordering::SeqCst);
        let rt_c = Arc::clone(&rt);
        let stale_spawn = tokio::spawn(async move {
            rt_c.spawn_subagent_managed(req(sid, "PROMPT_A", false), Some("tenant-a"))
                .await
        });
        wait_n(&store.paused_tx, 1, sid).await;
        reclaim_b(&rt, sid).await;
        if ghost_first {
            store.pause_before.store(1, Ordering::SeqCst);
            store.release_tx.send_modify(|g| *g += 1);
            wait_n(&store.paused_tx, 2, sid).await;
        }
        let out_b = rt
            .spawn_subagent_managed(req(sid, "PROMPT_B", false), Some("tenant-b"))
            .await
            .unwrap();
        wait_n(&model.b_entered, 1, sid).await;
        store.release_tx.send_modify(|g| *g += 1);
        let err = tokio::time::timeout(Duration::from_secs(5), stale_spawn)
            .await
            .unwrap()
            .unwrap()
            .expect_err("stale tenant-a spawn must fail closed")
            .to_string();
        assert!(err.contains("tenant ownership changed"), "{sid}: {err}");
        let list = rt.list_subagents(sid);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].child_session_id, out_b.child_session_id);
        model.b_release.send_modify(|g| *g += 1);
        let ev = rt
            .wait_subagent(sid, &out_b.child_session_id, None)
            .await
            .unwrap();
        assert_eq!(ev.summary, "TENANT_B_INTACT");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pre_turn_and_mid_turn_drained_steers_requeue_on_transient_append_failure() {
    // 1. AV2-NEW-1A (mid-turn) & AV2-NEW-1B (pre-turn) on Cloud PG & SQLite modes.
    for (pre_turn, with_wal, sid) in [
        (false, false, "s-av2-mid-pg"),
        (false, true, "s-av2-mid-sq"),
        (true, false, "s-av2-pre-pg"),
        (true, true, "s-av2-pre-sq"),
    ] {
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = with_wal.then(|| Arc::new(InMemoryDurableInbox::new()));
        let echo = Arc::new(GatedEchoTool::new());
        let model = Arc::new(GatedStepModel::new(None, (!pre_turn).then_some("echo")));
        let rt = mk_av2_rt(&store, model, Some(&echo), durable.as_ref());
        create_hdr(&rt, sid, "default").await;
        if pre_turn {
            store.pause_read_remaining.store(1, Ordering::SeqCst);
        }
        let turn1 = spawn_go(&rt, sid);
        let label = if pre_turn { "PRE_STEER" } else { "MID_STEER" };
        let steer_task = if pre_turn {
            store.wait_reads_paused(1).await;
            let slot = rt.actors.get_existing(sid).await.expect("slot");
            let rt_c = Arc::clone(&rt);
            let task =
                tokio::spawn(
                    async move { rt_c.steer_message_for_tenant(sid, "default", label).await },
                );
            wait_for_inbox_seqs(&slot, &[1]).await;
            drop(slot);
            store.fail_append_remaining.store(2, Ordering::SeqCst);
            store.release_reads();
            Some(task)
        } else {
            echo.wait_entered(1).await;
            rt.steer_message_for_tenant(sid, "default", label)
                .await
                .unwrap();
            store.fail_append_remaining.store(2, Ordering::SeqCst);
            echo.release();
            None
        };
        assert!(tokio::time::timeout(Duration::from_secs(5), turn1)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        if let Some(st) = steer_task {
            tokio::time::timeout(Duration::from_secs(5), st)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        assert_evicts_to_zero(&rt, sid).await;
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        assert!(texts.iter().any(|t| t == label), "{sid}: {texts:?}");
        assert!(durable.as_ref().is_none_or(|d| d.is_empty()));
    }

    // 2. Combined FIFO: (a) unpersisted pre ahead of straggler; (b) committed pre not duplicated.
    for (fail_before_model, sid) in [(true, "s-av2-fifo-pre"), (false, "s-av2-fifo-mid")] {
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let model = Arc::new(GatedStepModel::new((!fail_before_model).then_some(0), None));
        let rt = mk_av2_rt(&store, Arc::clone(&model) as _, None, Some(&durable));
        create_hdr(&rt, sid, "default").await;
        store.pause_read_remaining.store(1, Ordering::SeqCst);
        let turn1 = spawn_go(&rt, sid);
        store.wait_reads_paused(1).await;
        let slot = rt.actors.get_existing(sid).await.expect("slot");
        let rt_c = Arc::clone(&rt);
        let pre = tokio::spawn(async move {
            rt_c.steer_message_for_tenant(sid, "default", "FIFO_1_PRE")
                .await
        });
        wait_for_inbox_seqs(&slot, &[1]).await;
        if fail_before_model {
            store.pause_append_remaining.store(1, Ordering::SeqCst);
            store.fail_append_remaining.store(2, Ordering::SeqCst);
            store.release_reads();
            store.wait_appends_paused(1).await;
            push_wal(
                &slot,
                &durable,
                sid,
                InboxTarget::NextTurn,
                "s",
                "FIFO_3_STRAG",
            )
            .await;
            drop(slot);
            store.release_appends();
        } else {
            store.release_reads();
            model.wait_entered(1).await;
            rt.steer_message_for_tenant(sid, "default", "FIFO_2_MID")
                .await
                .unwrap();
            push_wal(
                &slot,
                &durable,
                sid,
                InboxTarget::NextTurn,
                "s",
                "FIFO_3_STRAG",
            )
            .await;
            drop(slot);
            store.fail_append_remaining.store(2, Ordering::SeqCst);
            model.release();
        }
        let (t1, p) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(turn1, pre) })
                .await
                .unwrap();
        assert!(t1.unwrap().is_err());
        p.unwrap().unwrap();
        assert_evicts_to_zero(&rt, sid).await;
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        let expected: Vec<&str> = if fail_before_model {
            vec!["FIFO_1_PRE", "FIFO_3_STRAG"]
        } else {
            vec!["FIFO_1_PRE", "go", "FIFO_2_MID", "FIFO_3_STRAG"]
        };
        assert_eq!(texts, expected, "{sid}");
        assert!(durable.is_empty());
    }

    // 3. Persistent failure: requeued item stays in inbox & parked waiter gets Err (no false Ok).
    {
        let sid = "s-av2-persist-err";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let rt = mk_av2_rt(
            &store,
            Arc::new(GatedStepModel::new(None, None)),
            None,
            Some(&durable),
        );
        create_hdr(&rt, sid, "default").await;
        let slot = rt.actors.slot_for(sid).await;
        let (pre_seq, wal_key) = push_wal(
            &slot,
            &durable,
            sid,
            InboxTarget::NextStep,
            "p",
            "PERSIST_ERR",
        )
        .await;
        let state_rx = slot.subscribe_inbox_state();
        store.fail_append_remaining.store(100, Ordering::SeqCst);
        assert!(rt
            .send_message_with_attachments_for_tenant(sid, "default", "go", None, &[])
            .await
            .is_err());
        assert!(slot.inbox.contains_seq(pre_seq));
        assert!(!slot
            .inbox
            .is_seq_committed_for_lane("default", InboxTarget::NextStep, pre_seq));
        assert!(rt
            .drain_or_wait_pushed_item(
                &slot,
                sid,
                Some("default"),
                "default",
                (InboxTarget::NextStep, pre_seq),
                state_rx,
            )
            .await
            .is_err());
        rt.ack_durable_inbox_keys(&[wal_key]).await;
        assert!(slot.inbox.is_empty() && durable.is_empty());
        drop(slot);
        assert_evicts_to_zero(&rt, sid).await;
    }
}
