use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::ports::CoreResult;
use agistack_core::DerivedModelMessage;
use async_trait::async_trait;
use tokio::sync::Notify;

use crate::runtime::turn_quota::{
    TurnQuotaConfig, TurnQuotaLease, TurnQuotaPort, TurnQuotaRejection,
};
use crate::runtime::{HarnessConfig, HarnessRuntime};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResState {
    Active,
    Released,
    Expired,
}

#[derive(Debug, Clone)]
struct ResRecord {
    id: String,
    tenant_id: String,
    state: ResState,
    expires_at_ms: i64,
}

#[derive(Default)]
struct SyntheticQuotaState {
    limits: BTreeMap<String, u64>,
    suspended: BTreeSet<String>,
    fail_renew_for: BTreeSet<String>,
    reservations: BTreeMap<String, ResRecord>,
    idem_to_id: BTreeMap<String, String>,
    next_seq: u64,
    peak_active_by_tenant: BTreeMap<String, usize>,
    renew_calls: usize,
    duplicate_releases: usize,
    release_counts: BTreeMap<String, usize>,
    history_keys: Vec<(String, String, String)>,
}

#[derive(Clone, Default)]
pub(super) struct SyntheticTurnQuotaPort {
    inner: Arc<StdMutex<SyntheticQuotaState>>,
}

impl SyntheticTurnQuotaPort {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn set_limit(&self, tenant: &str, limit: u64) {
        self.inner
            .lock()
            .unwrap()
            .limits
            .insert(tenant.to_string(), limit);
    }

    pub(super) fn suspend(&self, tenant: &str) {
        self.inner
            .lock()
            .unwrap()
            .suspended
            .insert(tenant.to_string());
    }

    pub(super) fn set_fail_renew(&self, tenant: &str, fail: bool) {
        let mut g = self.inner.lock().unwrap();
        if fail {
            g.fail_renew_for.insert(tenant.to_string());
        } else {
            g.fail_renew_for.remove(tenant);
        }
    }

    fn seed_expired_reservation(&self, tenant: &str, idem_key: &str) -> String {
        let mut g = self.inner.lock().unwrap();
        g.next_seq += 1;
        let id = format!("qres-seed-{}", g.next_seq);
        let past = chrono::Utc::now().timestamp_millis() - 5_000;
        g.reservations.insert(
            id.clone(),
            ResRecord {
                id: id.clone(),
                tenant_id: tenant.to_string(),
                state: ResState::Active,
                expires_at_ms: past,
            },
        );
        g.idem_to_id.insert(idem_key.to_string(), id.clone());
        id
    }

    pub(super) fn active_count(&self, tenant: &str) -> usize {
        let now = chrono::Utc::now().timestamp_millis();
        self.inner
            .lock()
            .unwrap()
            .reservations
            .values()
            .filter(|r| {
                r.tenant_id == tenant && r.state == ResState::Active && r.expires_at_ms > now
            })
            .count()
    }

    pub(super) fn peak_active(&self, tenant: &str) -> usize {
        *self
            .inner
            .lock()
            .unwrap()
            .peak_active_by_tenant
            .get(tenant)
            .unwrap_or(&0)
    }

    pub(super) fn renew_calls(&self) -> usize {
        self.inner.lock().unwrap().renew_calls
    }

    pub(super) fn duplicate_releases(&self) -> usize {
        self.inner.lock().unwrap().duplicate_releases
    }

    pub(super) fn history(&self) -> Vec<(String, String, String)> {
        self.inner.lock().unwrap().history_keys.clone()
    }
}

#[async_trait]
impl TurnQuotaPort for SyntheticTurnQuotaPort {
    async fn reserve_turn(
        &self,
        tenant_id: &str,
        _resource_ref: &str,
        idempotency_key: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut g = self.inner.lock().unwrap();
        if g.suspended.contains(tenant_id) {
            return Err(TurnQuotaRejection::TenantSuspended(format!(
                "tenant '{tenant_id}' is suspended"
            )));
        }
        for rec in g.reservations.values_mut() {
            if rec.state == ResState::Active && rec.expires_at_ms <= now {
                rec.state = ResState::Expired;
            }
        }
        if let Some(existing_id) = g.idem_to_id.get(idempotency_key).cloned() {
            let rec = g.reservations.get(&existing_id).cloned().unwrap();
            if rec.state != ResState::Active || rec.expires_at_ms <= now {
                return Err(TurnQuotaRejection::LeaseLost(format!(
                    "reservation '{}' is no longer active",
                    rec.id
                )));
            }
            return Ok(TurnQuotaLease {
                reservation_id: rec.id,
                lease_expires_at_ms: rec.expires_at_ms,
            });
        }
        let active = g
            .reservations
            .values()
            .filter(|r| r.tenant_id == tenant_id && r.state == ResState::Active)
            .count();
        if let Some(&limit) = g.limits.get(tenant_id) {
            if (active as u64).saturating_add(1) > limit {
                return Err(TurnQuotaRejection::QuotaExceeded {
                    message: format!(
                        "tenant '{tenant_id}' exceeded concurrent_turns (current={active}, limit={limit})"
                    ),
                    limit,
                });
            }
        }
        g.next_seq += 1;
        let id = format!("qres-{}", g.next_seq);
        let expires_at_ms = now + ttl_ms.max(100);
        g.reservations.insert(
            id.clone(),
            ResRecord {
                id: id.clone(),
                tenant_id: tenant_id.to_string(),
                state: ResState::Active,
                expires_at_ms,
            },
        );
        g.idem_to_id.insert(idempotency_key.to_string(), id.clone());
        g.history_keys.push((
            tenant_id.to_string(),
            id.clone(),
            idempotency_key.to_string(),
        ));
        let new_active = active + 1;
        let entry = g
            .peak_active_by_tenant
            .entry(tenant_id.to_string())
            .or_insert(0);
        if new_active > *entry {
            *entry = new_active;
        }
        Ok(TurnQuotaLease {
            reservation_id: id,
            lease_expires_at_ms: expires_at_ms,
        })
    }

    async fn renew_turn_reservation(
        &self,
        tenant_id: &str,
        reservation_id: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection> {
        let now = chrono::Utc::now().timestamp_millis();
        let mut g = self.inner.lock().unwrap();
        g.renew_calls += 1;
        if g.suspended.contains(tenant_id) {
            return Err(TurnQuotaRejection::TenantSuspended(format!(
                "tenant '{tenant_id}' suspended mid-turn"
            )));
        }
        if g.fail_renew_for.contains(tenant_id) {
            return Err(TurnQuotaRejection::LeaseLost(
                "injected renewal failure".into(),
            ));
        }
        let Some(rec) = g.reservations.get_mut(reservation_id) else {
            return Err(TurnQuotaRejection::LeaseLost("reservation missing".into()));
        };
        if rec.state != ResState::Active || rec.expires_at_ms <= now {
            rec.state = ResState::Expired;
            return Err(TurnQuotaRejection::LeaseLost("reservation expired".into()));
        }
        rec.expires_at_ms = now + ttl_ms.max(100);
        Ok(TurnQuotaLease {
            reservation_id: rec.id.clone(),
            lease_expires_at_ms: rec.expires_at_ms,
        })
    }

    async fn release_turn_reservation(&self, reservation_id: &str) {
        let mut g = self.inner.lock().unwrap();
        let cnt = g
            .release_counts
            .entry(reservation_id.to_string())
            .or_insert(0);
        *cnt += 1;
        if *cnt > 1 {
            g.duplicate_releases += 1;
        }
        if let Some(rec) = g.reservations.get_mut(reservation_id) {
            if rec.state == ResState::Active {
                rec.state = ResState::Released;
            }
        }
    }
}

struct GatedModel {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    in_flight: Arc<AtomicUsize>,
    peak_in_flight: Arc<AtomicUsize>,
}

#[async_trait]
impl SurfaceModelPort for GatedModel {
    async fn generate_step(
        &self,
        _h: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak_in_flight.fetch_max(cur, Ordering::SeqCst);
        let should_wait = messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("HOLD")))
        });
        if should_wait {
            self.entered.notify_waiters();
            self.release.notified().await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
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
async fn concurrent_turns_enforced_across_sessions_and_isolated_per_tenant() {
    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-a", 1);
    quota.set_limit("tenant-b", 1);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let model = Arc::new(GatedModel {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak_in_flight: Arc::new(AtomicUsize::new(0)),
    });
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        model,
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .into_arc();

    for (sid, tid) in [
        ("s-a1", "tenant-a"),
        ("s-a2", "tenant-a"),
        ("s-b1", "tenant-b"),
    ] {
        rt.create_session_header_if_absent_for_tenant(sid, tid, None, None, None)
            .await
            .unwrap();
    }

    // Start detached Turn 1 for tenant-a (retains reservation until durable settlement).
    let rt1 = Arc::clone(&rt);
    let t1 = tokio::spawn(async move {
        rt1.send_message_with_attachments_for_tenant("s-a1", "tenant-a", "HOLD_A1", None, &[])
            .await
    });
    entered.notified().await;
    assert_eq!(quota.active_count("tenant-a"), 1);

    // Concurrent Turn 2 for tenant-a fails fast with QUOTA_EXCEEDED.
    let err = rt
        .send_message_with_attachments_for_tenant("s-a2", "tenant-a", "FAST_A2", None, &[])
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("QUOTA_EXCEEDED"),
        "expected QUOTA_EXCEEDED, got: {err}"
    );

    // Tenant-b remains unaffected (strict tenant isolation).
    let b_res = rt
        .send_message_with_attachments_for_tenant("s-b1", "tenant-b", "FAST_B1", None, &[])
        .await
        .unwrap();
    assert_eq!(b_res.reason, TurnEndReason::Completed);
    assert_eq!(quota.active_count("tenant-b"), 0);

    // Release Turn 1 and verify synchronous single release + immediate next turn admission.
    release.notify_waiters();
    assert_eq!(t1.await.unwrap().unwrap().reason, TurnEndReason::Completed);
    assert_eq!(quota.active_count("tenant-a"), 0);
    assert_eq!(quota.duplicate_releases(), 0);

    let a2_res = rt
        .send_message_with_attachments_for_tenant("s-a2", "tenant-a", "FAST_A2", None, &[])
        .await
        .unwrap();
    assert_eq!(a2_res.reason, TurnEndReason::Completed);
    assert_eq!(quota.active_count("tenant-a"), 0);
    assert_eq!(quota.peak_active("tenant-a"), 1);
}

#[tokio::test]
async fn long_running_turn_renews_lease_and_fences_execution_when_renewal_fails() {
    struct MultiStepTimedModel {
        step_sleep_ms: u64,
        steps_before_done: usize,
        step_count: AtomicUsize,
    }
    #[async_trait]
    impl SurfaceModelPort for MultiStepTimedModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let s = self.step_count.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(self.step_sleep_ms)).await;
            if s + 1 < self.steps_before_done {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: format!("c-{s}"),
                        name: "list_subagents".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "long-done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    // Part A: Turn lasts > 3x TTL (780ms vs 240ms TTL); heartbeat renews continuously.
    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-long", 1);
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(MultiStepTimedModel {
            step_sleep_ms: 260,
            steps_before_done: 3,
            step_count: AtomicUsize::new(0),
        }),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .with_turn_quota_config(TurnQuotaConfig {
        ttl_ms: 240,
        slot_wait_timeout_ms: 2_000,
    })
    .into_arc();

    for sid in ["s-long", "s-other"] {
        rt.create_session_header_if_absent_for_tenant(sid, "tenant-long", None, None, None)
            .await
            .unwrap();
    }

    let rt_bg = Arc::clone(&rt);
    let h = tokio::spawn(async move {
        rt_bg
            .send_message_with_attachments_for_tenant(
                "s-long",
                "tenant-long",
                "long job",
                None,
                &[],
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(360)).await;
    assert_eq!(quota.active_count("tenant-long"), 1);
    assert!(rt
        .send_message_with_attachments_for_tenant("s-other", "tenant-long", "second", None, &[])
        .await
        .is_err());

    assert_eq!(h.await.unwrap().unwrap().reason, TurnEndReason::Completed);
    assert!(quota.renew_calls() >= 2);
    assert_eq!(quota.active_count("tenant-long"), 0);
    assert_eq!(quota.duplicate_releases(), 0);

    // Part B: Renewal failure mid-turn cancels LoopCancellation and fences remaining steps.
    let quota_fail = SyntheticTurnQuotaPort::new();
    quota_fail.set_limit("tenant-fence", 1);
    let qf_cb = quota_fail.clone();
    let steps_seen = Arc::new(AtomicUsize::new(0));
    struct FenceModel {
        steps_seen: Arc<AtomicUsize>,
        on_step_0: Arc<dyn Fn() + Send + Sync>,
    }
    #[async_trait]
    impl SurfaceModelPort for FenceModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let s = self.steps_seen.fetch_add(1, Ordering::SeqCst);
            if s == 0 {
                (self.on_step_0)();
                tokio::time::sleep(Duration::from_millis(260)).await;
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-fence".into(),
                        name: "list_subagents".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "should-not-complete".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let rt_fence = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(FenceModel {
            steps_seen: Arc::clone(&steps_seen),
            on_step_0: Arc::new(move || qf_cb.set_fail_renew("tenant-fence", true)),
        }),
    )
    .with_turn_quota(Arc::new(quota_fail.clone()))
    .with_turn_quota_config(TurnQuotaConfig {
        ttl_ms: 210,
        slot_wait_timeout_ms: 2_000,
    })
    .into_arc();

    rt_fence
        .create_session_header_if_absent_for_tenant("s-fence", "tenant-fence", None, None, None)
        .await
        .unwrap();
    let fenced_out = rt_fence
        .send_message_with_attachments_for_tenant("s-fence", "tenant-fence", "run", None, &[])
        .await;
    match fenced_out {
        Ok(r) => assert_eq!(r.reason, TurnEndReason::Aborted),
        Err(e) => assert!(
            e.is_cancelled() || e.to_string().contains("QUOTA_LEASE_LOST"),
            "unexpected error on renewal failure: {e}"
        ),
    }
    assert_eq!(steps_seen.load(Ordering::SeqCst), 1);
    assert_eq!(quota_fail.active_count("tenant-fence"), 0);
    assert_eq!(quota_fail.duplicate_releases(), 0);
}

#[tokio::test]
async fn interrupted_turn_recovery_reclaims_expired_slot_and_rejects_settled_replay() {
    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-rec", 1);

    let stale_key = "turn:tenant-rec:s-rec:old-attempt:seg-0";
    let _stale_id = quota.seed_expired_reservation("tenant-rec", stale_key);

    let replay_err = quota
        .reserve_turn("tenant-rec", "session/s-rec", stale_key, 5_000)
        .await
        .unwrap_err();
    assert!(matches!(replay_err, TurnQuotaRejection::LeaseLost(_)));

    let call_count = Arc::new(AtomicU64::new(0));
    struct SimpleOkModel(Arc<AtomicU64>);
    #[async_trait]
    impl SurfaceModelPort for SimpleOkModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "recovered-ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(SimpleOkModel(Arc::clone(&call_count))),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-rec", "tenant-rec", None, None, None)
        .await
        .unwrap();
    let res = rt
        .send_message_with_attachments_for_tenant("s-rec", "tenant-rec", "resume", None, &[])
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(call_count.load(Ordering::SeqCst), 1);
    assert_eq!(quota.active_count("tenant-rec"), 0);
    assert_eq!(quota.duplicate_releases(), 0);

    let (_, _, settled_key) = quota.history().last().cloned().unwrap();
    let settled_replay = quota
        .reserve_turn("tenant-rec", "session/s-rec", &settled_key, 5_000)
        .await
        .unwrap_err();
    assert!(matches!(settled_replay, TurnQuotaRejection::LeaseLost(_)));
}

#[tokio::test]
async fn recovered_replacement_reusing_operation_attempt_acquires_fresh_quota_key() {
    use agistack_core::agent::loop_driver::LoopCancellation;

    let quota = SyntheticTurnQuotaPort::new();
    quota.set_limit("tenant-upg", 1);

    struct CountingOkModel(AtomicU64);
    #[async_trait]
    impl SurfaceModelPort for CountingOkModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "recovered-replacement-ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(CountingOkModel(AtomicU64::new(0))),
    )
    .with_turn_quota(Arc::new(quota.clone()))
    .into_arc();

    // 1. Original execution reserves with `record.attempt`, then releases when paused for upgrade.
    let shared_attempt = "op-attempt-upgrade-shared";
    let cancel1 = LoopCancellation::new();
    let g1 = rt
        .acquire_turn_quota("tenant-upg", "s-upg", Some(shared_attempt), 0, &cancel1)
        .await
        .unwrap()
        .expect("initial execution guard");
    assert_eq!(quota.active_count("tenant-upg"), 1);
    g1.release().await;
    assert_eq!(quota.active_count("tenant-upg"), 0);

    // Replaying the exact released reservation key directly at TurnQuotaPort MUST still fail closed.
    let (_, _, first_key) = quota.history().last().cloned().unwrap();
    assert!(first_key.contains(shared_attempt));
    let direct_replay = quota
        .reserve_turn("tenant-upg", "session/s-upg", &first_key, 5_000)
        .await
        .unwrap_err();
    assert!(matches!(direct_replay, TurnQuotaRejection::LeaseLost(_)));

    // 2. Recovered replacement (`recovery.rs::restart`) reuses the same `record.attempt` for
    //    journal ownership; Harness acquires a fresh reservation identity and enforces cap=1.
    let cancel2 = LoopCancellation::new();
    let g2 = rt
        .acquire_turn_quota("tenant-upg", "s-upg", Some(shared_attempt), 0, &cancel2)
        .await
        .unwrap()
        .expect("recovered execution must acquire a fresh quota reservation");
    assert_eq!(quota.active_count("tenant-upg"), 1);
    let (_, _, second_key) = quota.history().last().cloned().unwrap();
    assert!(second_key.contains(shared_attempt));
    assert_ne!(
        first_key, second_key,
        "recovered execution must not collide with prior released reservation key"
    );

    // Concurrency cap=1 remains strictly enforced during the recovered execution.
    let cancel3 = LoopCancellation::new();
    let over = rt
        .acquire_turn_quota("tenant-upg", "s-upg-other", Some("other"), 0, &cancel3)
        .await;
    assert!(
        over.is_err() && over.err().unwrap().to_string().contains("QUOTA_EXCEEDED"),
        "cap=1 must still reject concurrent turns during recovered execution"
    );

    g2.release().await;
    assert_eq!(quota.active_count("tenant-upg"), 0);
    assert_eq!(quota.peak_active("tenant-upg"), 1);
    assert_eq!(quota.duplicate_releases(), 0);
}
