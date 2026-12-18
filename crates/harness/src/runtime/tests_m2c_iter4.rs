//! Iteration 4 deterministic multi-threaded concurrency regression tests
//! covering all 3 Gate 3 blocking findings:
//! 1. Inline HITL AB-BA deadlock (`ApprovalLedger::stage_pending`, atomic
//!    `activate_staged_and_register_waiter`, and lock-free `resolve_approval_inner`).
//! 2. Shared `InboxSyncState::flushed_seq` multi-tenant TOCTOU (for both live
//!    steers and background `SubagentSettled` receipts).
//! 3. Concurrent idle batch drain transient `append_events` failure peer requeue
//!    (for both SQLite/Desktop `with_wal = true` and Cloud PG `with_wal = false`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventEnvelope, SessionEventPayload,
    SessionHeader, SessionMetaUpdate, SessionPersistencePort, StopReason, ToolCallSpec,
    TurnEndReason,
};
use agistack_core::agent::subagent::SubagentSettledEvent;
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::Notify;

use crate::guards::PermissionPreset;
use crate::runtime::actor_registry::SessionSlot;
use crate::runtime::approval_broker::{ApprovalDecision, ApprovalLedger};
use crate::runtime::durable_inbox::{DurableInboxPort, InMemoryDurableInbox};
use crate::runtime::subagent_storage::deliver_parent_receipt;
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;

struct ControllablePersistence {
    inner: InMemorySessionPersistence,
    target_session: String,
    staged_gate: Option<(Arc<OnceLock<ApprovalLedger>>, String)>,
    pause_read_remaining: AtomicUsize,
    read_paused: Arc<Notify>,
    read_release: Arc<Notify>,
    fail_read_header: AtomicBool,
    pause_append_remaining: AtomicUsize,
    append_paused: Arc<Notify>,
    append_release: Arc<Notify>,
    fail_append_remaining: AtomicUsize,
}

impl ControllablePersistence {
    fn new(target_session: &str) -> Self {
        Self {
            inner: InMemorySessionPersistence::new(),
            target_session: target_session.to_string(),
            staged_gate: None,
            pause_read_remaining: AtomicUsize::new(0),
            read_paused: Arc::new(Notify::new()),
            read_release: Arc::new(Notify::new()),
            fail_read_header: AtomicBool::new(false),
            pause_append_remaining: AtomicUsize::new(0),
            append_paused: Arc::new(Notify::new()),
            append_release: Arc::new(Notify::new()),
            fail_append_remaining: AtomicUsize::new(0),
        }
    }

    fn with_staged_gate(mut self, cell: Arc<OnceLock<ApprovalLedger>>, call_id: &str) -> Self {
        self.staged_gate = Some((cell, call_id.to_string()));
        self
    }

    fn take_budget(counter: &AtomicUsize) -> bool {
        counter
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
            .is_ok()
    }

    fn should_pause_read(&self, session_id: &str) -> bool {
        if session_id != self.target_session {
            return false;
        }
        if let Some((cell, call_id)) = &self.staged_gate {
            let staged = cell
                .get()
                .is_some_and(|l| l.has_staged_pending(session_id, call_id));
            if !staged {
                return false;
            }
        }
        Self::take_budget(&self.pause_read_remaining)
    }
}

// Another worker can release the gate as soon as it observes the pause.
// notify_waiters does not retain a permit for future Notified instances.
fn signal_pause<'a>(
    paused: &Notify,
    release: &'a Notify,
) -> impl std::future::Future<Output = ()> + 'a {
    let resume = release.notified();
    paused.notify_waiters();
    resume
}

#[test]
fn immediate_release_before_first_poll_is_not_lost() {
    use futures::FutureExt;
    let paused = Notify::new();
    let release = Notify::new();
    let entered = paused.notified();
    let resume = signal_pause(&paused, &release);
    assert_eq!(entered.now_or_never(), Some(()));
    release.notify_waiters();
    assert_eq!(resume.now_or_never(), Some(()));
}

#[async_trait]
impl SessionPersistencePort for ControllablePersistence {
    async fn append_events(&self, sid: &str, events: &[SessionEventEnvelope]) -> CoreResult<()> {
        if sid == self.target_session && Self::take_budget(&self.pause_append_remaining) {
            signal_pause(&self.append_paused, &self.append_release).await;
        }
        if sid == self.target_session && Self::take_budget(&self.fail_append_remaining) {
            return Err(CoreError::Storage("injected append_events failure".into()));
        }
        self.inner.append_events(sid, events).await
    }

    async fn append_events_for_tenant(
        &self,
        sid: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if sid == self.target_session && Self::take_budget(&self.pause_append_remaining) {
            signal_pause(&self.append_paused, &self.append_release).await;
        }
        if sid == self.target_session && Self::take_budget(&self.fail_append_remaining) {
            return Err(CoreError::Storage(
                "injected append_events_for_tenant failure".into(),
            ));
        }
        self.inner
            .append_events_for_tenant(sid, expected_tenant, events)
            .await
    }

    async fn load_events(&self, sid: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.inner.load_events(sid).await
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

    async fn read_header(&self, sid: &str) -> CoreResult<Option<SessionHeader>> {
        if self.should_pause_read(sid) {
            let res = self.inner.read_header(sid).await;
            signal_pause(&self.read_paused, &self.read_release).await;
            if self.fail_read_header.load(Ordering::SeqCst) {
                return Err(CoreError::Storage("injected read_header failure".into()));
            }
            return res;
        }
        self.inner.read_header(sid).await
    }

    async fn update_session_meta(
        &self,
        sid: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        self.inner.update_session_meta(sid, update, now_ms).await
    }

    async fn delete_session(&self, sid: &str) -> CoreResult<bool> {
        self.inner.delete_session(sid).await
    }

    async fn delete_session_for_tenant(&self, sid: &str, expected: &str) -> CoreResult<bool> {
        self.inner.delete_session_for_tenant(sid, expected).await
    }
}

struct OkIdleModel;

#[async_trait]
impl SurfaceModelPort for OkIdleModel {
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

fn collect_spliced_texts(events: &[SessionEventEnvelope]) -> Vec<String> {
    let mut out = Vec::new();
    for ev in events {
        if let SessionEventPayload::InboxSpliced { inserted, .. } = &ev.payload {
            for item in inserted {
                for block in &item.content {
                    if let ContentBlock::Text { text } = block {
                        out.push(text.clone());
                    }
                }
            }
        }
    }
    out
}

async fn wait_for_inbox_seq(slot: &SessionSlot, seq: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !slot.inbox.contains_seq(seq) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for inbox seq {seq}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn assert_evicts_to_zero(rt: &HarnessRuntime, context: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let _ = rt.evict_idle_slots().await;
        if rt.cached_slot_count().await == 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{context}: slot remained pinned (cached={})",
            rt.cached_slot_count().await
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inline_hitl_hides_pending_until_waiter_registered_and_eager_resolve_never_deadlocks() {
    struct ElevatedBashHost(Arc<AtomicUsize>);
    #[async_trait]
    impl ToolHost for ElevatedBashHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["bash".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "bash").then(|| ToolDefinition::new("bash", "shell", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::elevated()
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("bash_ok".into())
        }
    }

    struct CallBashModel {
        step: AtomicUsize,
        call_id: String,
    }
    #[async_trait]
    impl SurfaceModelPort for CallBashModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.step.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: self.call_id.clone(),
                        name: "bash".into(),
                        raw_arguments: r#"{"command":"echo ok"}"#.into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "done inline".into(),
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

    // Part A: Pause inside ApprovalBroker::resolve_tenant's read_header right after
    // PermissionPresetPolicy::evaluate staged "c-race-1".
    let sid = "s-hitl-race";
    let cid = "c-race-1";
    let exec_count = Arc::new(AtomicUsize::new(0));
    let ledger_cell: Arc<OnceLock<ApprovalLedger>> = Arc::new(OnceLock::new());
    let store =
        Arc::new(ControllablePersistence::new(sid).with_staged_gate(Arc::clone(&ledger_cell), cid));
    store.pause_read_remaining.store(1, Ordering::SeqCst);

    let rt = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(CallBashModel {
            step: AtomicUsize::new(0),
            call_id: cid.into(),
        }),
    )
    .with_tool_provider(Arc::new(ElevatedBashHost(Arc::clone(&exec_count))))
    .into_arc();
    let _ = ledger_cell.set(rt.approvals().clone());

    rt.create_session_header_if_absent_for_tenant(sid, "default", None, None, None)
        .await
        .unwrap();

    let entered = store.read_paused.notified();
    let rt_turn = Arc::clone(&rt);
    let turn_handle = tokio::spawn(async move {
        rt_turn
            .send_message_with_attachments_for_tenant(sid, "default", "run bash", None, &[])
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("ApprovalBroker::resolve_tenant must pause after stage_pending");

    // 1. Pending MUST remain hidden from list_pending_approvals until waiter registration.
    assert!(rt.list_pending_approvals(sid).is_empty());
    assert!(rt.approvals().has_staged_pending(sid, cid));
    assert!(!rt.approvals().has_waiter(sid, cid));

    // 2. Cross-tenant caller MUST fail closed with tenant ownership error (403, no 400 leak).
    let xtenant_err = tokio::time::timeout(
        Duration::from_secs(2),
        rt.resolve_approval_for_tenant(sid, "attacker-tenant", cid, ApprovalDecision::ApproveOnce),
    )
    .await
    .expect("cross-tenant resolve must not deadlock")
    .expect_err("cross-tenant resolve must fail");
    assert!(xtenant_err.to_string().contains("tenant ownership changed"));

    // 3. Bogus call_id while turn is running MUST fail fast without deadlocking on slot.lock.
    let bogus_err = tokio::time::timeout(
        Duration::from_secs(2),
        rt.resolve_approval_for_tenant(sid, "default", "bogus-call", ApprovalDecision::ApproveOnce),
    )
    .await
    .expect("bogus call_id must fail fast without deadlock")
    .expect_err("bogus call_id must fail");
    assert!(bogus_err.to_string().contains("no pending approval"));

    // 4. Spawn TWO eager resolvers racing ApprovalBroker::resolve_tenant().await (proving BOTH
    //    deadlock-free inline handoff AND instant [Ok, Err] double-approve semantics).
    let rt_r1 = Arc::clone(&rt);
    let r1_task = tokio::spawn(async move {
        rt_r1
            .resolve_approval_for_tenant(sid, "default", cid, ApprovalDecision::ApproveOnce)
            .await
    });
    let rt_r2 = Arc::clone(&rt);
    let r2_task = tokio::spawn(async move {
        rt_r2
            .resolve_approval_for_tenant(sid, "default", cid, ApprovalDecision::ApproveOnce)
            .await
    });

    tokio::time::sleep(Duration::from_millis(25)).await;
    store.read_release.notify_waiters();

    let (r1, r2, turn_res) = tokio::time::timeout(Duration::from_secs(5), async {
        (
            r1_task.await.unwrap(),
            r2_task.await.unwrap(),
            turn_handle.await.unwrap(),
        )
    })
    .await
    .expect("eager inline approval + double-approve must complete without AB-BA deadlock");

    let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    let err_count = usize::from(r1.is_err()) + usize::from(r2.is_err());
    assert_eq!((ok_count, err_count), (1, 1));
    let dup_err = r1.err().or_else(|| r2.err()).unwrap();
    assert!(dup_err.to_string().contains("no pending approval"));

    let completed = turn_res.expect("turn must complete inline");
    assert_eq!(completed.reason, TurnEndReason::Completed);
    assert_eq!(completed.turn, 1);
    assert_eq!(completed.steps_executed, 2);
    assert_eq!(completed.final_text.as_deref(), Some("done inline"));
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    assert!(rt.list_pending_approvals(sid).is_empty());
    assert!(!rt.approvals().has_staged_pending(sid, cid));

    // Part B: If ApprovalBroker::resolve_tenant fails with storage Err, staged_pending is
    // cleaned up AND any waiting eager resolver wakes promptly with Err instead of hanging.
    let sid_err = "s-hitl-err";
    let cid_err = "c-race-err";
    let err_cell: Arc<OnceLock<ApprovalLedger>> = Arc::new(OnceLock::new());
    let store_err = Arc::new(
        ControllablePersistence::new(sid_err).with_staged_gate(Arc::clone(&err_cell), cid_err),
    );
    store_err.pause_read_remaining.store(1, Ordering::SeqCst);
    store_err.fail_read_header.store(true, Ordering::SeqCst);

    let rt_err = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store_err) as Arc<dyn SessionPersistencePort>,
        Arc::new(CallBashModel {
            step: AtomicUsize::new(0),
            call_id: cid_err.into(),
        }),
    )
    .with_tool_provider(Arc::new(ElevatedBashHost(Arc::new(AtomicUsize::new(0)))))
    .into_arc();
    let _ = err_cell.set(rt_err.approvals().clone());
    rt_err
        .create_session_header_if_absent_for_tenant(sid_err, "default", None, None, None)
        .await
        .unwrap();

    let entered_err = store_err.read_paused.notified();
    let rt_err_turn = Arc::clone(&rt_err);
    let err_turn = tokio::spawn(async move {
        rt_err_turn
            .send_message_with_attachments_for_tenant(sid_err, "default", "run bash", None, &[])
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered_err)
        .await
        .expect("broker must pause inside read_header");

    let rt_err_res = Arc::clone(&rt_err);
    let waiter_res = tokio::spawn(async move {
        rt_err_res
            .resolve_approval_for_tenant(sid_err, "default", cid_err, ApprovalDecision::ApproveOnce)
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    store_err.read_release.notify_waiters();

    let (res_out, _turn_out) = tokio::time::timeout(Duration::from_secs(5), async {
        (waiter_res.await.unwrap(), err_turn.await.unwrap())
    })
    .await
    .expect("eager resolver must wake and fail cleanly when resolve_tenant fails");
    assert!(res_out.is_err());
    assert!(!rt_err.approvals().has_staged_pending(sid_err, cid_err));
    assert!(rt_err.list_pending_approvals(sid_err).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cross_tenant_reclaim_shared_flushed_seq_never_returns_ok_or_pins_slot_for_steer_and_receipt(
) {
    // Subtest A (Challenger 2 av2_c): stale tenant-a steer racing delete + tenant-b reclaim
    // while tenant-b's B-1 + B-2 advance shared InboxSyncState::flushed_seq past stale_a's seq.
    let sid = "s-shared-seq";
    let store = Arc::new(ControllablePersistence::new(sid));
    let durable = Arc::new(InMemoryDurableInbox::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            slot_idle_ttl_secs: 0,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
        Arc::new(OkIdleModel),
    )
    .with_durable_inbox(Arc::clone(&durable) as Arc<dyn DurableInboxPort>)
    .into_arc();

    rt.create_session_header_if_absent_for_tenant(sid, "tenant-a", None, None, None)
        .await
        .unwrap();

    store.pause_read_remaining.store(1, Ordering::SeqCst);
    let a_paused = store.read_paused.notified();
    let rt_a = Arc::clone(&rt);
    let stale_a_task = tokio::spawn(async move {
        rt_a.steer_message_for_tenant(sid, "tenant-a", "STALE_A_POISON")
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), a_paused)
        .await
        .expect("stale tenant-a steer must pause after read_header");

    assert!(rt.delete_session_for_tenant(sid, "tenant-a").await.unwrap());
    assert!(rt
        .create_session_header_if_absent_for_tenant(sid, "tenant-b", None, None, None)
        .await
        .unwrap());

    store.pause_append_remaining.store(1, Ordering::SeqCst);
    let b1_paused = store.append_paused.notified();
    let rt_b1 = Arc::clone(&rt);
    let b1_task =
        tokio::spawn(async move { rt_b1.steer_message_for_tenant(sid, "tenant-b", "B-1").await });
    tokio::time::timeout(Duration::from_secs(5), b1_paused)
        .await
        .expect("tenant-b B-1 must hold slot2.lock inside append_events");

    let slot2 = rt.actors.get_existing(sid).await.unwrap();
    store.read_release.notify_waiters();
    wait_for_inbox_seq(&slot2, 2).await;

    let rt_b2 = Arc::clone(&rt);
    let b2_task =
        tokio::spawn(async move { rt_b2.steer_message_for_tenant(sid, "tenant-b", "B-2").await });
    wait_for_inbox_seq(&slot2, 3).await;

    store.append_release.notify_waiters();
    let (b1_res, b2_res, stale_a_res) = tokio::time::timeout(Duration::from_secs(5), async {
        (
            b1_task.await.unwrap(),
            b2_task.await.unwrap(),
            stale_a_task.await.unwrap(),
        )
    })
    .await
    .expect("shared flushed_seq TOCTOU scenario must settle cleanly");

    assert!(b1_res.is_ok());
    assert!(b2_res.is_ok());
    let a_err = stale_a_res.expect_err("stale tenant-a steer MUST fail closed, never Ok(())");
    assert!(a_err.to_string().contains("tenant ownership changed"));
    drop(slot2);

    assert_evicts_to_zero(&rt, "av2_c steer reclaim").await;
    assert!(durable.list_all().await.unwrap().is_empty());
    let texts = collect_spliced_texts(&store.load_events(sid).await.unwrap());
    assert!(texts.iter().any(|t| t == "B-1"));
    assert!(texts.iter().any(|t| t == "B-2"));
    assert!(!texts.iter().any(|t| t == "STALE_A_POISON"));

    // Subtest B (Challenger 2 av2_c_bis): stale tenant-a SubagentSettled receipt racing
    // delete + tenant-b reclaim + shared flushed_seq advance must NEVER pin tenant-b's slot.
    let sid_r = "s-shared-rcpt";
    let store_r = Arc::new(ControllablePersistence::new(sid_r));
    let rt_r = HarnessRuntime::new(
        HarnessConfig {
            slot_idle_ttl_secs: 0,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store_r) as Arc<dyn SessionPersistencePort>,
        Arc::new(OkIdleModel),
    )
    .into_arc();

    rt_r.create_session_header_if_absent_for_tenant(sid_r, "tenant-a", None, None, None)
        .await
        .unwrap();

    store_r.pause_read_remaining.store(1, Ordering::SeqCst);
    let rcpt_paused = store_r.read_paused.notified();
    let rt_rcpt = Arc::clone(&rt_r);
    let rcpt_task = tokio::spawn(async move {
        deliver_parent_receipt(
            &rt_rcpt,
            sid_r,
            Some("tenant-a"),
            &SubagentSettledEvent {
                path: "lead/w".into(),
                child_session_id: "sub-stale-a".into(),
                parent_path: "lead".into(),
                summary: "STALE_A_RECEIPT".into(),
                stop_reason: "completed".into(),
                failed: false,
            },
        )
        .await;
    });
    tokio::time::timeout(Duration::from_secs(5), rcpt_paused)
        .await
        .expect("stale tenant-a receipt must pause after read_header");

    assert!(rt_r
        .delete_session_for_tenant(sid_r, "tenant-a")
        .await
        .unwrap());
    assert!(rt_r
        .create_session_header_if_absent_for_tenant(sid_r, "tenant-b", None, None, None)
        .await
        .unwrap());

    store_r.pause_append_remaining.store(1, Ordering::SeqCst);
    let rb1_paused = store_r.append_paused.notified();
    let rt_rb1 = Arc::clone(&rt_r);
    let rb1_task = tokio::spawn(async move {
        rt_rb1
            .steer_message_for_tenant(sid_r, "tenant-b", "RB-1")
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), rb1_paused)
        .await
        .expect("tenant-b RB-1 must hold slot lock");

    let slot_r2 = rt_r.actors.get_existing(sid_r).await.unwrap();
    store_r.read_release.notify_waiters();
    wait_for_inbox_seq(&slot_r2, 2).await;

    let rt_rb2 = Arc::clone(&rt_r);
    let rb2_task = tokio::spawn(async move {
        rt_rb2
            .steer_message_for_tenant(sid_r, "tenant-b", "RB-2")
            .await
    });
    wait_for_inbox_seq(&slot_r2, 3).await;

    store_r.append_release.notify_waiters();
    let (rb1, rb2, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        (
            rb1_task.await.unwrap(),
            rb2_task.await.unwrap(),
            rcpt_task.await.unwrap(),
        )
    })
    .await
    .expect("receipt reclaim scenario must finish promptly");
    assert!(rb1.is_ok());
    assert!(rb2.is_ok());
    drop(slot_r2);

    assert_evicts_to_zero(&rt_r, "av2_c_bis receipt reclaim").await;
    let texts_r = collect_spliced_texts(&store_r.load_events(sid_r).await.unwrap());
    assert!(!texts_r.iter().any(|t| t == "STALE_A_RECEIPT"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_idle_batch_drain_transient_append_failure_requeues_peer_for_sqlite_and_cloud_pg(
) {
    for with_wal in [true, false] {
        for (mode, fail_budget) in [("transient", 1usize), ("persistent", 2usize)] {
            let sid = format!(
                "s-batch-{}-{mode}",
                if with_wal { "wal" } else { "cloud-pg" }
            );
            let store = Arc::new(ControllablePersistence::new(&sid));
            let durable = with_wal.then(|| Arc::new(InMemoryDurableInbox::new()));
            let mut rt = HarnessRuntime::new(
                HarnessConfig {
                    use_llm_compaction_summarizer: false,
                    ..HarnessConfig::default()
                },
                Arc::clone(&store) as Arc<dyn SessionPersistencePort>,
                Arc::new(OkIdleModel),
            );
            if let Some(d) = &durable {
                rt = rt.with_durable_inbox(Arc::clone(d) as Arc<dyn DurableInboxPort>);
            }
            let rt = rt.into_arc();

            rt.create_session_header_if_absent_for_tenant(&sid, "default", None, None, None)
                .await
                .unwrap();

            let slot = rt.actors.slot_for(&sid).await;
            let held_guard = SessionSlot::try_lock_slot(&slot).expect("idle slot must lock");

            let rt1 = Arc::clone(&rt);
            let sid1 = sid.clone();
            let t1 = tokio::spawn(async move {
                rt1.steer_message_for_tenant(&sid1, "default", "PEER_STEER_1")
                    .await
            });
            let rt2 = Arc::clone(&rt);
            let sid2 = sid.clone();
            let t2 = tokio::spawn(async move {
                rt2.steer_message_for_tenant(&sid2, "default", "PEER_STEER_2")
                    .await
            });

            wait_for_inbox_seq(&slot, 1).await;
            wait_for_inbox_seq(&slot, 2).await;

            store
                .fail_append_remaining
                .store(fail_budget, Ordering::SeqCst);
            drop(held_guard);

            let (r1, r2) = tokio::time::timeout(Duration::from_secs(5), async {
                (t1.await.unwrap(), t2.await.unwrap())
            })
            .await
            .expect("concurrent idle batch drain must complete cleanly");

            let texts = collect_spliced_texts(&store.load_events(&sid).await.unwrap());
            if fail_budget == 1 {
                assert_ne!(r1.is_ok(), r2.is_ok());
                let (ok_msg, err_msg) = if r1.is_ok() {
                    ("PEER_STEER_1", "PEER_STEER_2")
                } else {
                    ("PEER_STEER_2", "PEER_STEER_1")
                };
                assert!(
                    texts.iter().any(|t| t == ok_msg),
                    "with_wal={with_wal}: accepted peer '{ok_msg}' MUST persist: {texts:?}"
                );
                assert!(
                    !texts.iter().any(|t| t == err_msg),
                    "with_wal={with_wal}: failed caller '{err_msg}' must not persist: {texts:?}"
                );
            } else {
                assert!(r1.is_err(), "with_wal={with_wal}: persistent r1 must fail");
                assert!(r2.is_err(), "with_wal={with_wal}: persistent r2 must fail");
                assert!(texts.is_empty());
            }
            assert!(slot.inbox.is_empty());
            if let Some(d) = &durable {
                assert!(d.list_all().await.unwrap().is_empty());
            }
        }
    }
}
