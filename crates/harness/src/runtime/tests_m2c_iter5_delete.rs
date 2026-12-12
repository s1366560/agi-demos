//! Iteration 5 Cluster 2 deterministic multi-threaded session-delete tests:
//! - Race A/B: queued `WorkspaceWrite` `bash`, default `FullAccess` `ask_user` +
//!   `run_idle_wakeup_turn`, and unscoped `delete_session` never deadlock (`< 500ms`)
//! - Race C: deterministic single-turn startup window (`verify_session_tenant` pause)
//!   + 20-round `0..2ms` stagger stress (`20/20` zero deadlocks)
//! - Race D1/D2: cross-tenant delete isolation & immediate same-ID reclaim inline HITL
//! - Race E: 5-way concurrent duplicate deletes, non-turn lock holder, and aborted delete future
//! - Race F: continuous turn-flood starvation resistance + zero zombie slots

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::session::TurnEndReason;

use super::tests_m2c_iter5_support::{
    assert_evicts_to_zero, mk_hitl_rt, wait_for_lock_waiters, wait_for_pending_approval,
    Iter5Persistence,
};
use crate::guards::PermissionPreset;
use crate::runtime::approval_broker::ApprovalDecision;
use crate::runtime::durable_inbox::{DurableInboxPort, InMemoryDurableInbox};
use crate::session_actor::HarnessRuntime;

fn spawn_tenant_turn(
    rt: &Arc<HarnessRuntime>,
    sid: &'static str,
    tenant: &'static str,
    prompt: &'static str,
) -> tokio::task::JoinHandle<
    agistack_core::ports::CoreResult<agistack_core::agent::loop_driver::LoopTurnResult>,
> {
    let rt = Arc::clone(rt);
    tokio::spawn(async move {
        rt.send_message_with_attachments_for_tenant(sid, tenant, prompt, None, &[])
            .await
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_session_never_deadlocks_against_queued_turns_and_idle_wakeup_hitl() {
    // 4A: WorkspaceWrite bash + queued Turn 2 + delete_session_for_tenant.
    {
        let sid = "s-del-q-bash";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let llm_calls = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            store,
            Some(Arc::clone(&durable)),
            Arc::clone(&llm_calls),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();

        let t1 = spawn_tenant_turn(&rt, sid, "tenant-a", "turn-1");
        let _p = wait_for_pending_approval(&rt, sid).await;
        let slot = rt.actors.get_existing(sid).await.expect("active slot");
        let t2 = spawn_tenant_turn(&rt, sid, "tenant-a", "turn-2");
        wait_for_lock_waiters(&slot, 3).await;

        assert!(tokio::time::timeout(
            Duration::from_millis(500),
            rt.delete_session_for_tenant(sid, "tenant-a"),
        )
        .await
        .expect("4A delete_session_for_tenant deadlocked")
        .unwrap());

        let (r1, r2) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(t1, t2) })
            .await
            .expect("4A turns did not settle");
        let _ = r1.unwrap();
        let err2 = r2
            .unwrap()
            .expect_err("queued Turn 2 must fail")
            .to_string();
        assert!(err2.contains("was deleted"), "4A Turn 2 err: {err2}");

        drop(slot);
        assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
        assert!(rt.list_pending_approvals(sid).is_empty());
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt.read_session_header(sid).await.unwrap().is_none());
        assert!(durable.list_all().await.unwrap().is_empty());
    }

    // 4B: Default FullAccess ask_user + queued run_idle_wakeup_turn + delete_session_for_tenant.
    {
        let sid = "s-del-q-ask";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let llm_calls = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::FullAccess,
            "ask_user",
            store,
            Some(Arc::clone(&durable)),
            Arc::clone(&llm_calls),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();

        let t1 = spawn_tenant_turn(&rt, sid, "tenant-a", "turn-1");
        assert_eq!(wait_for_pending_approval(&rt, sid).await.kind, "ask_user");
        let slot = rt.actors.get_existing(sid).await.expect("active slot");

        rt.steer_message_for_tenant(sid, "tenant-a", "WAKEUP_STEER")
            .await
            .unwrap();
        let wakeup = tokio::spawn({
            let rt = Arc::clone(&rt);
            let slot = Arc::clone(&slot);
            async move { rt.run_idle_wakeup_turn(sid, Some("tenant-a"), slot).await }
        });
        wait_for_lock_waiters(&slot, 3).await;

        assert!(tokio::time::timeout(
            Duration::from_millis(500),
            rt.delete_session_for_tenant(sid, "tenant-a"),
        )
        .await
        .expect("4B delete_session_for_tenant deadlocked")
        .unwrap());

        let _ = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(t1, wakeup) })
            .await
            .expect("4B tasks did not settle");
        drop(slot);
        assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
        assert!(rt.list_pending_approvals(sid).is_empty());
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt.read_session_header(sid).await.unwrap().is_none());
        assert!(durable.list_all().await.unwrap().is_empty());
    }

    // 4C: Unscoped delete_session + default FullAccess ask_user + queued Turn 2 (no resurrection).
    {
        let sid = "s-del-unscoped";
        let store = Arc::new(Iter5Persistence::new(sid));
        let llm_calls = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::FullAccess,
            "ask_user",
            store,
            None,
            Arc::clone(&llm_calls),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header(sid, None, None, None)
            .await
            .unwrap();

        let t1 = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move { rt.send_message(sid, "turn-1", None).await }
        });
        assert_eq!(wait_for_pending_approval(&rt, sid).await.kind, "ask_user");
        let slot = rt.actors.get_existing(sid).await.expect("active slot");
        let t2 = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move { rt.send_message(sid, "turn-2", None).await }
        });
        wait_for_lock_waiters(&slot, 3).await;

        assert!(
            tokio::time::timeout(Duration::from_millis(500), rt.delete_session(sid))
                .await
                .expect("4C unscoped delete_session deadlocked")
                .unwrap()
        );

        let (r1, r2) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(t1, t2) })
            .await
            .expect("4C tasks did not settle");
        let _ = r1.unwrap();
        let err2 = r2.unwrap().expect_err("4C Turn 2 must fail").to_string();
        assert!(err2.contains("was deleted"), "4C Turn 2 err: {err2}");

        drop(slot);
        assert_eq!(llm_calls.load(Ordering::SeqCst), 1);
        assert!(rt.list_pending_approvals(sid).is_empty());
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt.read_session_header(sid).await.unwrap().is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_session_for_tenant_never_deadlocks_in_single_turn_startup_window() {
    // 5A: Deterministic verify_session_tenant pause barrier (before ActiveTurnGuard::enter).
    {
        let sid = "s-del-startup";
        let store = Arc::new(Iter5Persistence::new(sid));
        let durable = Arc::new(InMemoryDurableInbox::new());
        let llm_calls = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::clone(&store),
            Some(Arc::clone(&durable)),
            Arc::clone(&llm_calls),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();

        store.pause_read_remaining.store(1, Ordering::SeqCst);
        let t1 = spawn_tenant_turn(&rt, sid, "tenant-a", "startup");
        store.wait_reads_paused(1).await;

        let slot = rt
            .actors
            .get_existing(sid)
            .await
            .expect("slot locked by t1");
        assert!(slot.lock.try_lock().is_err());
        assert!(!slot.is_turn_running() && slot.active_tenant_snapshot().is_none());

        let mut slot_rx = slot.subscribe_inbox_state();
        let _ = *slot_rx.borrow_and_update();
        let del = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move { rt.delete_session_for_tenant(sid, "tenant-a").await }
        });
        tokio::time::timeout(
            Duration::from_secs(5),
            slot_rx.wait_for(|_| slot.has_pending_delete_for_tenant("tenant-a")),
        )
        .await
        .expect("delete must register pending_delete")
        .unwrap();

        store.release_reads();
        assert!(tokio::time::timeout(Duration::from_millis(500), del)
            .await
            .expect("5A startup-window delete deadlocked")
            .unwrap()
            .unwrap());
        let t1_err = tokio::time::timeout(Duration::from_secs(2), t1)
            .await
            .expect("5A t1 timed out")
            .unwrap()
            .expect_err("5A t1 must fast-abort")
            .to_string();
        assert!(t1_err.contains("was deleted"), "5A t1 err: {t1_err}");

        assert_eq!(llm_calls.load(Ordering::SeqCst), 0);
        drop(slot_rx);
        drop(slot);
        assert!(rt.list_pending_approvals(sid).is_empty());
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt.read_session_header(sid).await.unwrap().is_none());
        assert!(durable.list_all().await.unwrap().is_empty());
    }

    // 5B: 20-round 0..2ms stagger stress against inline HITL.
    {
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::new(Iter5Persistence::new("none")),
            None,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        for round in 0..20usize {
            let sid = format!("s-stagger-{round}");
            rt.create_session_header_if_absent_for_tenant(&sid, "tenant-a", None, None, None)
                .await
                .unwrap();
            let t1 = tokio::spawn({
                let rt = Arc::clone(&rt);
                let sid = sid.clone();
                async move {
                    rt.send_message_with_attachments_for_tenant(&sid, "tenant-a", "go", None, &[])
                        .await
                }
            });
            let stagger_us = ((round % 5) * 400) as u64;
            if stagger_us > 0 {
                tokio::time::sleep(Duration::from_micros(stagger_us)).await;
            }
            assert!(
                tokio::time::timeout(
                    Duration::from_millis(500),
                    rt.delete_session_for_tenant(&sid, "tenant-a"),
                )
                .await
                .unwrap_or_else(|_| panic!("stagger round {round} deadlocked"))
                .unwrap(),
                "stagger round {round} must delete"
            );
            let _ = tokio::time::timeout(Duration::from_secs(2), t1)
                .await
                .unwrap_or_else(|_| panic!("stagger round {round} turn hung"));
            assert!(rt.list_pending_approvals(&sid).is_empty());
            assert!(rt.read_session_header(&sid).await.unwrap().is_none());
        }
        assert_eq!(rt.cached_slot_count().await, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_tenant_delete_isolation_reclaim_duplicates_aborted_future_and_flood() {
    // 6A (Race D1): Cross-tenant delete never disrupts tenant-b live inline HITL.
    {
        let sid = "s-xtenant-del";
        let exec_count = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::new(Iter5Persistence::new(sid)),
            None,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&exec_count),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
            .await
            .unwrap();
        let tb = spawn_tenant_turn(&rt, sid, "tenant-b", "run");
        let p = wait_for_pending_approval(&rt, sid).await;
        assert!(!tokio::time::timeout(
            Duration::from_millis(500),
            rt.delete_session_for_tenant(sid, "tenant-a"),
        )
        .await
        .expect("6A cross-tenant delete blocked")
        .unwrap());
        assert!(!rt.active_cancel_token(sid).await.unwrap().is_cancelled());
        assert_eq!(rt.list_pending_approvals(sid).len(), 1);

        rt.resolve_approval_for_tenant(sid, "tenant-b", &p.call_id, ApprovalDecision::ApproveOnce)
            .await
            .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(2), tb)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(res.reason, TurnEndReason::Completed);
        assert_eq!(res.steps_executed, 2);
        assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    }

    // 6B (Race D2): Stale tenant-a delete paused after read_header vs delete + tenant-b reclaim.
    {
        let sid = "s-reclaim-d2";
        let store = Arc::new(Iter5Persistence::new(sid));
        let exec_count = Arc::new(AtomicUsize::new(0));
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::clone(&store),
            None,
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&exec_count),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        store.pause_read_remaining.store(1, Ordering::SeqCst);
        let stale_del = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move { rt.delete_session_for_tenant(sid, "tenant-a").await }
        });
        store.wait_reads_paused(1).await;

        assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt
            .create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
            .await
            .unwrap());
        let tb = spawn_tenant_turn(&rt, sid, "tenant-b", "run-b");
        let p_b = wait_for_pending_approval(&rt, sid).await;

        store.release_reads();
        assert!(!tokio::time::timeout(Duration::from_millis(500), stale_del)
            .await
            .expect("6B stale delete blocked")
            .unwrap()
            .unwrap());
        assert!(!rt.active_cancel_token(sid).await.unwrap().is_cancelled());
        assert_eq!(rt.list_pending_approvals(sid).len(), 1);

        rt.resolve_approval_for_tenant(
            sid,
            "tenant-b",
            &p_b.call_id,
            ApprovalDecision::ApproveOnce,
        )
        .await
        .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(2), tb)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(res.reason, TurnEndReason::Completed);
        assert_eq!(exec_count.load(Ordering::SeqCst), 1);
        assert_evicts_to_zero(&rt, "6B").await;
    }

    // 6C (Race E): 5-way concurrent duplicate deletes + aborted delete future cleanup.
    {
        let sid = "s-dup-del";
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::new(Iter5Persistence::new(sid)),
            None,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        let t1 = spawn_tenant_turn(&rt, sid, "tenant-a", "run");
        let _ = wait_for_pending_approval(&rt, sid).await;

        let handles: Vec<_> = (0..5)
            .map(|_| {
                let rt = Arc::clone(&rt);
                tokio::spawn(
                    async move { rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap() },
                )
            })
            .collect();
        let mut true_count = 0usize;
        for h in handles {
            if tokio::time::timeout(Duration::from_millis(500), h)
                .await
                .expect("6C duplicate delete deadlocked")
                .unwrap()
            {
                true_count += 1;
            }
        }
        assert_eq!(
            true_count, 1,
            "exactly one duplicate delete must return true"
        );
        let _ = tokio::time::timeout(Duration::from_secs(2), t1).await;
        assert_eq!(rt.cached_slot_count().await, 0);

        let sid_abort = "s-abort-del";
        rt.create_session_header_if_absent_for_tenant(sid_abort, "tenant-a", None, None, None)
            .await
            .unwrap();
        let lock_guard = rt.session_turn_lock(sid_abort).await;
        let slot = rt.actors.get_existing(sid_abort).await.expect("slot");
        let mut slot_rx = slot.subscribe_inbox_state();
        let _ = *slot_rx.borrow_and_update();
        let del = tokio::spawn({
            let rt = Arc::clone(&rt);
            async move { rt.delete_session_for_tenant(sid_abort, "tenant-a").await }
        });
        tokio::time::timeout(
            Duration::from_secs(5),
            slot_rx.wait_for(|_| slot.has_pending_delete_for_tenant("tenant-a")),
        )
        .await
        .unwrap()
        .unwrap();
        del.abort();
        let _ = del.await;
        assert!(!slot.has_any_pending_delete());
        drop(slot_rx);
        drop(slot);
        drop(lock_guard);
        rt.steer_message_for_tenant(sid_abort, "tenant-a", "AFTER_ABORT")
            .await
            .expect("steer must succeed after aborted delete future");
    }

    // 6D (Race F): Continuous turn-flood starvation resistance + zero zombie slots.
    {
        let sid = "s-flood-del";
        let rt = mk_hitl_rt(
            PermissionPreset::WorkspaceWrite,
            "bash",
            Arc::new(Iter5Persistence::new(sid)),
            None,
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
            .await
            .unwrap();
        let t1 = spawn_tenant_turn(&rt, sid, "tenant-a", "t1");
        let _ = wait_for_pending_approval(&rt, sid).await;
        let slot = rt.actors.get_existing(sid).await.expect("active slot");

        let queued: Vec<_> = (0..4)
            .map(|_| spawn_tenant_turn(&rt, sid, "tenant-a", "queued"))
            .collect();
        wait_for_lock_waiters(&slot, 6).await;

        let stop_flood = Arc::new(AtomicBool::new(false));
        let flood_task = tokio::spawn({
            let rt = Arc::clone(&rt);
            let stop = Arc::clone(&stop_flood);
            async move {
                let mut futs = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    futs.push(spawn_tenant_turn(&rt, sid, "tenant-a", "flood"));
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                for f in futs {
                    let _ = f.await;
                }
            }
        });

        assert!(tokio::time::timeout(
            Duration::from_millis(500),
            rt.delete_session_for_tenant(sid, "tenant-a"),
        )
        .await
        .expect("6D delete starved under continuous turn flood")
        .unwrap());

        stop_flood.store(true, Ordering::SeqCst);
        let _ = tokio::time::timeout(Duration::from_secs(5), flood_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), t1).await;
        for q in queued {
            let _ = tokio::time::timeout(Duration::from_secs(2), q).await;
        }
        drop(slot);
        assert_eq!(rt.cached_slot_count().await, 0);
        assert!(rt.read_session_header(sid).await.unwrap().is_none());
    }
}
