//! Iteration 5 Cluster 1 deterministic multi-threaded regression tests:
//! - Per-`(tenant_id, InboxTarget)` lane commit watermarks (`av2_a_bis`, `av2_a_quater`,
//!   `av2_a_ter` 5x loop, same-tenant `NextStep` vs `NextTurn` lane isolation, tenant normalization)
//! - Turn-1-finish -> Turn-2-enter ABA closure (`None => yield_now + continue`)
//! - R2 Polish #1 (pre-committed `S1` vs newer peer `S3` transient `append_events` failure)
//! - R2 Polish #2 (`turn_executor.rs` post-turn `stragglers` transient failure requeue for
//!   Cloud PG `durable_inbox: None` and SQLite `durable_inbox: Some`)

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionPersistencePort, TurnEndReason,
};
use agistack_core::ports::{CoreResult, ToolHost};

use super::tests_m2c_iter3_durability::OkModel;
use super::tests_m2c_iter5_support::{
    assert_evicts_to_zero, collect_spliced_texts, mk_reclaim_cfg, settled_evt, wait_for_inbox_seqs,
    wait_for_lock_waiters, GatedEchoTool, GatedStepModel, Iter5Persistence,
};
use crate::runtime::actor_registry::{SessionInbox, SessionSlot};
use crate::runtime::durable_inbox::{DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox};
use crate::runtime::subagent_storage::deliver_parent_receipt;
use crate::session_actor::HarnessRuntime;

fn spawn_steer(
    rt: &Arc<HarnessRuntime>,
    sid: &str,
    tenant: &'static str,
    text: &'static str,
) -> tokio::task::JoinHandle<CoreResult<()>> {
    let rt = Arc::clone(rt);
    let sid = sid.to_string();
    tokio::spawn(async move { rt.steer_message_for_tenant(&sid, tenant, text).await })
}

async fn push_wal_item(
    slot: &SessionSlot,
    durable: &InMemoryDurableInbox,
    sid: &str,
    tenant: &str,
    target: InboxTarget,
    id: &str,
    text: &str,
) -> u64 {
    let q = QueuedInput {
        message_id: id.into(),
        content: vec![ContentBlock::Text { text: text.into() }],
        source: MessageSource::User,
    };
    let wal = DurableInboxEntry::new(sid, tenant, true, None, target, q.clone(), 10);
    durable.put(&wal).await.unwrap();
    slot.inbox
        .push_with_durable_key(target, q, Some(tenant.into()), Some(wal.key))
}

async fn setup_reclaimed_b1_b2(
    rt: &Arc<HarnessRuntime>,
    store: &Arc<Iter5Persistence>,
    sid: &str,
) -> (
    Arc<SessionSlot>,
    tokio::task::JoinHandle<CoreResult<()>>,
    tokio::task::JoinHandle<CoreResult<()>>,
) {
    store.wait_reads_paused(2).await;
    assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
    assert!(rt
        .create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
        .await
        .unwrap());

    store.pause_append_remaining.store(1, Ordering::SeqCst);
    let b1 = spawn_steer(rt, sid, "tenant-b", "B-1");
    store.wait_appends_paused(1).await;
    let slot2 = rt.actors.get_existing(sid).await.expect("slot2 must exist");

    store.release_reads();
    wait_for_inbox_seqs(&slot2, &[2, 3]).await;

    let b2 = spawn_steer(rt, sid, "tenant-b", "B-2");
    wait_for_inbox_seqs(&slot2, &[4]).await;
    (slot2, b1, b2)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_stale_tenant_a_steers_fail_closed_on_idle_and_active_reclaimed_slot() {
    // 1A (av2_a_bis): Two concurrent stale tenant-a steers on idle reclaimed tenant-b slot.
    {
        let sid = "s-av2-bis";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::new(OkModel),
        )
        .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
        .into_arc();

        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        store.pause_read_remaining.store(2, Ordering::SeqCst);
        let a1 = spawn_steer(&rt, sid, "tenant-a", "STALE_A1");
        let a2 = spawn_steer(&rt, sid, "tenant-a", "STALE_A2");
        let (slot2, b1, b2) = setup_reclaimed_b1_b2(&rt, &store, sid).await;
        store.release_appends();

        let (rb1, rb2, ra1, ra2) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(b1, b2, a1, a2)
        })
        .await
        .expect("av2_a_bis must settle cleanly");
        rb1.unwrap().expect("B-1 must succeed");
        rb2.unwrap().expect("B-2 must succeed");
        for (tag, res) in [("a1", ra1.unwrap()), ("a2", ra2.unwrap())] {
            let err = res
                .expect_err(&format!("{tag} must fail closed"))
                .to_string();
            assert!(err.contains("tenant ownership changed"), "{tag}: {err}");
        }
        drop(slot2);
        assert_evicts_to_zero(&rt, "av2_a_bis").await;
        assert!(durable.list_all().await.unwrap().is_empty());
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        assert!(texts.iter().any(|t| t == "B-1") && texts.iter().any(|t| t == "B-2"));
        assert!(!texts.iter().any(|t| t == "STALE_A1" || t == "STALE_A2"));
    }

    // 1B (av2_a_quater): Active tenant-b turn mismatch drain removing both stale tenant-a steers.
    {
        let sid = "s-av2-quater";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let model = Arc::new(GatedStepModel::new(Some(0), None));
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
        )
        .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
        .into_arc();

        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        store.pause_read_remaining.store(2, Ordering::SeqCst);
        let a1 = spawn_steer(&rt, sid, "tenant-a", "STALE_Q1");
        let a2 = spawn_steer(&rt, sid, "tenant-a", "STALE_Q2");
        let (slot2, b1, b2) = setup_reclaimed_b1_b2(&rt, &store, sid).await;

        let b_turn = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move {
                rt.send_message_with_attachments_for_tenant(sid, "tenant-b", "active-b", None, &[])
                    .await
            }
        });
        wait_for_lock_waiters(&slot2, 3).await;
        store.release_appends();
        model.wait_entered(1).await;

        let (rb1, rb2, ra1, ra2) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(b1, b2, a1, a2)
        })
        .await
        .expect("av2_a_quater steers must settle while b_turn is still running");
        rb1.unwrap().expect("B-1 must succeed");
        rb2.unwrap().expect("B-2 must succeed");
        for (tag, res) in [("q1", ra1.unwrap()), ("q2", ra2.unwrap())] {
            let err = res
                .expect_err(&format!("{tag} must fail closed"))
                .to_string();
            assert!(err.contains("tenant ownership changed"), "{tag}: {err}");
        }

        model.release();
        let turn_res = tokio::time::timeout(Duration::from_secs(5), b_turn)
            .await
            .expect("b_turn timed out")
            .unwrap()
            .unwrap();
        assert_eq!(turn_res.reason, TurnEndReason::Completed);
        drop(slot2);
        assert_evicts_to_zero(&rt, "av2_a_quater").await;
        assert!(durable.list_all().await.unwrap().is_empty());
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        assert!(!texts.iter().any(|t| t == "STALE_Q1" || t == "STALE_Q2"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_steer_and_receipt_fail_closed_and_next_step_never_satisfies_next_turn_lane() {
    // 2A (av2_a_ter): 5x loop of stale steer + stale SubagentSettled receipt on reclaimed slot.
    for iter in 0..5 {
        let sid = format!("s-av2-ter-{iter}");
        let store = Arc::new(Iter5Persistence::new(&sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::new(OkModel),
        )
        .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
        .into_arc();

        rt.create_session_header_if_absent_for_tenant(&sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        store.pause_read_remaining.store(2, Ordering::SeqCst);
        let steer_a = spawn_steer(&rt, &sid, "tenant-a", "STALE_A_STEER");
        let rcpt_a = tokio::spawn({
            let rt = Arc::clone(&rt);
            let sid = sid.clone();
            async move {
                let evt = settled_evt("child-a", "STALE_A_RCPT");
                deliver_parent_receipt(&rt, &sid, Some("tenant-a"), &evt).await;
            }
        });
        let (slot2, b1, b2) = setup_reclaimed_b1_b2(&rt, &store, &sid).await;
        store.release_appends();

        let (rb1, rb2, ra_steer, ra_rcpt) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(b1, b2, steer_a, rcpt_a)
        })
        .await
        .expect("av2_a_ter must settle cleanly");
        rb1.unwrap().expect("B-1 must succeed");
        rb2.unwrap().expect("B-2 must succeed");
        ra_rcpt.unwrap();
        let err = ra_steer
            .unwrap()
            .expect_err("stale steer must fail closed")
            .to_string();
        assert!(
            err.contains("tenant ownership changed"),
            "iter {iter}: {err}"
        );
        drop(slot2);
        assert_evicts_to_zero(&rt, &sid).await;
        assert!(durable.list_all().await.unwrap().is_empty());
        let texts = collect_spliced_texts(&store.load_events(&sid).await.unwrap());
        assert!(texts.iter().any(|t| t == "B-1") && texts.iter().any(|t| t == "B-2"));
        assert!(!texts
            .iter()
            .any(|t| t == "STALE_A_STEER" || t == "STALE_A_RCPT"));
    }

    // 2B: Lane isolation + tenant whitespace/empty normalization (unit + runtime mid-turn).
    let unit_inbox = SessionInbox::new();
    assert!(unit_inbox.mark_lane_flushed(" tenant-b ", InboxTarget::NextStep, 5));
    assert!(unit_inbox.is_seq_committed_for_lane("tenant-b", InboxTarget::NextStep, 5));
    assert!(!unit_inbox.is_seq_committed_for_lane("tenant-b", InboxTarget::NextTurn, 1));
    assert!(!unit_inbox.is_seq_committed_for_lane("tenant-a", InboxTarget::NextStep, 1));
    assert!(unit_inbox.mark_lane_flushed("  ", InboxTarget::NextTurn, 3));
    assert!(unit_inbox.is_seq_committed_for_lane("default", InboxTarget::NextTurn, 3));
    assert!(unit_inbox.is_seq_committed_for_lane("", InboxTarget::NextTurn, 3));

    let sid = "s-lane-iso";
    let store = Arc::new(Iter5Persistence::new(sid));
    let model = Arc::new(GatedStepModel::new(Some(1), Some("echo")));
    let echo = Arc::new(GatedEchoTool::new());
    let rt = HarnessRuntime::new(
        mk_reclaim_cfg(),
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_tool_provider(Arc::clone(&echo) as Arc<dyn ToolHost>)
    .into_arc();

    rt.create_session_header_if_absent_for_tenant(sid, "default", None, None, None)
        .await
        .unwrap();
    let turn1 = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move {
            rt.send_message_with_attachments_for_tenant(sid, "default", "go", None, &[])
                .await
        }
    });
    echo.wait_entered(1).await;
    let slot = rt.actors.get_existing(sid).await.expect("active slot");
    let seq_nt = slot.inbox.push(
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "nt-rcpt-1".into(),
            content: vec![ContentBlock::Text {
                text: "LANE_RECEIPT".into(),
            }],
            source: MessageSource::User,
        },
        Some(" default ".into()),
    );
    rt.steer_message_for_tenant(sid, "default", "MID_STEER")
        .await
        .unwrap();
    let seq_ns = seq_nt + 1;

    echo.release();
    model.wait_entered(2).await;

    assert!(slot
        .inbox
        .is_seq_committed_for_lane("default", InboxTarget::NextStep, seq_ns));
    assert!(slot
        .inbox
        .is_seq_committed_for_lane("  ", InboxTarget::NextStep, seq_ns));
    assert!(!slot
        .inbox
        .is_seq_committed_for_lane("default", InboxTarget::NextTurn, seq_nt));

    let drained = slot
        .inbox
        .drain_target_for_tenant(InboxTarget::NextTurn, Some("default"));
    assert_eq!(drained.len(), 1);
    assert!(!slot.inbox.contains_seq(seq_nt));
    assert!(!slot
        .inbox
        .is_seq_committed_for_lane("default", InboxTarget::NextTurn, seq_nt));
    slot.inbox.requeue_front(drained);

    model.release();
    let res = tokio::time::timeout(Duration::from_secs(5), turn1)
        .await
        .expect("lane turn timed out")
        .unwrap()
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert!(slot
        .inbox
        .is_seq_committed_for_lane("default", InboxTarget::NextTurn, seq_nt));
    let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
    assert!(texts.iter().any(|t| t == "MID_STEER") && texts.iter().any(|t| t == "LANE_RECEIPT"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aba_turn_transition_precommitted_caller_and_post_turn_straggler_requeue() {
    // 3A: ABA Turn-1-finish -> Turn-2-enter (`turn_running == true && active_tenant == None`).
    {
        let sid = "s-aba";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::new(OkModel),
        )
        .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
        .into_arc();

        rt.create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
            .await
            .unwrap();
        let slot = rt.actors.slot_for(sid).await;
        let my_seq = push_wal_item(
            &slot,
            &durable,
            sid,
            "tenant-a",
            InboxTarget::NextStep,
            "aba-stale-1",
            "ABA_STALE",
        )
        .await;
        let state_rx = slot.subscribe_inbox_state();

        let hold = SessionSlot::try_lock_slot(&slot).unwrap();
        slot.set_turn_running(true);
        let drain_task = tokio::spawn({
            let rt = Arc::clone(&rt);
            let slot = Arc::clone(&slot);
            async move {
                rt.drain_or_wait_pushed_item(
                    &slot,
                    sid,
                    Some("tenant-a"),
                    "tenant-a",
                    (InboxTarget::NextStep, my_seq),
                    state_rx,
                )
                .await
            }
        });
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert!(
            !drain_task.is_finished(),
            "ABA None window must yield+continue, never break with false Ok"
        );
        *slot.active_tenant.lock().unwrap() = Some("tenant-b".into());
        let err = tokio::time::timeout(Duration::from_secs(5), drain_task)
            .await
            .expect("ABA task must finish once tenant-b enters")
            .unwrap()
            .expect_err("ABA stale tenant-a must fail closed")
            .to_string();
        assert!(err.contains("tenant ownership changed"), "ABA err: {err}");
        assert!(slot.inbox.is_empty() && durable.list_all().await.unwrap().is_empty());
        slot.set_turn_running(false);
        *slot.active_tenant.lock().unwrap() = None;
        drop(hold);
    }

    // 3B (R2 Polish #1): Pre-committed S1 + newer peer S3 transient append_events failure.
    {
        let sid = "s-precommit";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let rt = Arc::new(
            HarnessRuntime::new(
                mk_reclaim_cfg(),
                Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
                Arc::new(OkModel),
            )
            .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "default", None, None, None)
            .await
            .unwrap();
        rt.steer_message_for_tenant(sid, "default", "S1_COMMITTED")
            .await
            .unwrap();
        let slot = rt.actors.get_existing(sid).await.expect("slot");
        let s3_seq = push_wal_item(
            &slot,
            &durable,
            sid,
            "default",
            InboxTarget::NextStep,
            "s3-peer",
            "S3_PEER_RETRY",
        )
        .await;

        store.fail_append_remaining.store(1, Ordering::SeqCst);
        {
            let _guard = SessionSlot::try_lock_slot(&slot).unwrap();
            let res = rt
                .flush_inbox_while_locked(
                    &slot,
                    sid,
                    Some("default"),
                    "default",
                    Some((InboxTarget::NextStep, 1)),
                )
                .await;
            assert!(res.is_ok(), "pre-committed S1 must never get Err: {res:?}");
            assert!(slot.inbox.contains_seq(s3_seq));
        }
        store.fail_append_remaining.store(1, Ordering::SeqCst);
        rt.drain_or_wait_pushed_item(
            &slot,
            sid,
            Some("default"),
            "default",
            (InboxTarget::NextStep, 1),
            slot.subscribe_inbox_state(),
        )
        .await
        .expect("pre-committed S1 drain must succeed");
        assert_eq!(store.fail_append_remaining.swap(0, Ordering::SeqCst), 1);

        {
            let _guard = SessionSlot::try_lock_slot(&slot).unwrap();
            assert!(rt
                .flush_inbox_while_locked(
                    &slot,
                    sid,
                    Some("default"),
                    "default",
                    Some((InboxTarget::NextStep, s3_seq)),
                )
                .await
                .unwrap());
        }
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        assert_eq!(texts, vec!["S1_COMMITTED", "S3_PEER_RETRY"]);
        assert!(slot.inbox.is_empty() && durable.list_all().await.unwrap().is_empty());
    }

    // 3C (R2 Polish #2): Post-turn straggler transient failure requeue (Cloud PG & SQLite modes).
    for (with_wal, sid) in [(false, "s-straggler-pg"), (true, "s-straggler-sqlite")] {
        let store =
            Arc::new(Iter5Persistence::new(sid).with_fail_append_match("POST_TURN_STRAGGLER_RCPT"));
        store.fail_append_remaining.store(1, Ordering::SeqCst);
        let durable = with_wal.then(|| Arc::new(InMemoryDurableInbox::new()));
        let model = Arc::new(GatedStepModel::new(Some(0), None));
        let mut rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
            Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
        );
        if let Some(d) = &durable {
            rt = rt.with_durable_inbox(Arc::clone(d) as Arc<dyn DurableInboxPort>);
        }
        let rt = rt.into_arc();
        rt.create_session_header_if_absent_for_tenant(sid, "default", None, None, None)
            .await
            .unwrap();

        let turn1 = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move {
                rt.send_message_with_attachments_for_tenant(sid, "default", "hi", None, &[])
                    .await
            }
        });
        model.wait_entered(1).await;
        let slot = rt.actors.get_existing(sid).await.expect("active slot");
        if let Some(d) = &durable {
            let (t, id, txt) = (
                InboxTarget::NextTurn,
                "straggler-wal-1",
                "POST_TURN_STRAGGLER_RCPT",
            );
            push_wal_item(&slot, d, sid, "default", t, id, txt).await;
        } else {
            let evt = settled_evt("child-straggler", "POST_TURN_STRAGGLER_RCPT");
            deliver_parent_receipt(&rt, sid, Some("default"), &evt).await;
        }

        model.release();
        let _ = tokio::time::timeout(Duration::from_secs(5), turn1)
            .await
            .unwrap()
            .unwrap();
        let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
        assert!(
            texts.iter().any(|t| t == "POST_TURN_STRAGGLER_RCPT"),
            "with_wal={with_wal}"
        );
        assert!(slot.inbox.is_empty());
        assert!(durable.as_ref().is_none_or(|d| d.is_empty()));
        drop(slot);
        assert_evicts_to_zero(&rt, sid).await;
    }
}
