//! Deterministic virtual-time unit tests for [`LeaseElector`] deadline enforcement under slow
//! Kubernetes API RPC latency and near-deadline retries.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use k8s_openapi::api::coordination::v1::Lease;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::metrics::OperatorMetrics;

use super::leader::{LeaderLoopExit, LeaseConfig, LeaseElector, LeaseError, LeasePort};

#[derive(Clone, Debug)]
enum StepBehavior {
    OkAfter(Duration),
    FailAfter(Duration, String),
}

struct DelayedLeaseState {
    leases: BTreeMap<(String, String), Lease>,
    next_rv: u64,
    get_steps: VecDeque<StepBehavior>,
    create_steps: VecDeque<StepBehavior>,
    replace_steps: VecDeque<StepBehavior>,
    default_behavior: StepBehavior,
}

/// Configurable in-memory [`LeasePort`] injecting deterministic per-RPC latency and faults.
struct DelayedLeasePort {
    state: Mutex<DelayedLeaseState>,
    replace_calls: AtomicUsize,
}

impl DelayedLeasePort {
    fn new(default_behavior: StepBehavior) -> Self {
        Self {
            state: Mutex::new(DelayedLeaseState {
                leases: BTreeMap::new(),
                next_rv: 0,
                get_steps: VecDeque::new(),
                create_steps: VecDeque::new(),
                replace_steps: VecDeque::new(),
                default_behavior,
            }),
            replace_calls: AtomicUsize::new(0),
        }
    }

    fn push_get(&self, step: StepBehavior) {
        self.state.lock().unwrap().get_steps.push_back(step);
    }

    fn push_create(&self, step: StepBehavior) {
        self.state.lock().unwrap().create_steps.push_back(step);
    }

    fn push_replace(&self, step: StepBehavior) {
        self.state.lock().unwrap().replace_steps.push_back(step);
    }

    fn replace_call_count(&self) -> usize {
        self.replace_calls.load(Ordering::Acquire)
    }

    fn next_step(queue: &mut VecDeque<StepBehavior>, default: &StepBehavior) -> StepBehavior {
        queue.pop_front().unwrap_or_else(|| default.clone())
    }
}

#[async_trait]
impl LeasePort for DelayedLeasePort {
    async fn get_lease(&self, ns: &str, name: &str) -> Result<Option<Lease>, LeaseError> {
        let step = {
            let mut st = self.state.lock().unwrap();
            let default = st.default_behavior.clone();
            Self::next_step(&mut st.get_steps, &default)
        };
        match step {
            StepBehavior::OkAfter(delay) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Ok(self
                    .state
                    .lock()
                    .unwrap()
                    .leases
                    .get(&(ns.to_string(), name.to_string()))
                    .cloned())
            }
            StepBehavior::FailAfter(delay, msg) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Err(LeaseError::Api(msg))
            }
        }
    }

    async fn create_lease(&self, ns: &str, lease: &Lease) -> Result<Lease, LeaseError> {
        let step = {
            let mut st = self.state.lock().unwrap();
            let default = st.default_behavior.clone();
            Self::next_step(&mut st.create_steps, &default)
        };
        match step {
            StepBehavior::OkAfter(delay) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut st = self.state.lock().unwrap();
                let name = lease
                    .metadata
                    .name
                    .clone()
                    .ok_or_else(|| LeaseError::Api("lease missing metadata.name".into()))?;
                let key = (ns.to_string(), name.clone());
                if st.leases.contains_key(&key) {
                    return Err(LeaseError::Conflict(format!(
                        "lease '{name}' already exists"
                    )));
                }
                st.next_rv += 1;
                let mut stored = lease.clone();
                stored.metadata.namespace = Some(ns.to_string());
                stored.metadata.resource_version = Some(st.next_rv.to_string());
                st.leases.insert(key, stored.clone());
                Ok(stored)
            }
            StepBehavior::FailAfter(delay, msg) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Err(LeaseError::Api(msg))
            }
        }
    }

    async fn replace_lease(
        &self,
        ns: &str,
        name: &str,
        lease: &Lease,
    ) -> Result<Lease, LeaseError> {
        self.replace_calls.fetch_add(1, Ordering::AcqRel);
        let step = {
            let mut st = self.state.lock().unwrap();
            let default = st.default_behavior.clone();
            Self::next_step(&mut st.replace_steps, &default)
        };
        match step {
            StepBehavior::OkAfter(delay) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut st = self.state.lock().unwrap();
                let key = (ns.to_string(), name.to_string());
                let Some(existing) = st.leases.get(&key) else {
                    return Err(LeaseError::NotFound(format!("lease '{name}' not found")));
                };
                if lease.metadata.resource_version != existing.metadata.resource_version {
                    return Err(LeaseError::Conflict("resourceVersion mismatch".into()));
                }
                st.next_rv += 1;
                let mut stored = lease.clone();
                stored.metadata.name = Some(name.to_string());
                stored.metadata.namespace = Some(ns.to_string());
                stored.metadata.resource_version = Some(st.next_rv.to_string());
                st.leases.insert(key, stored.clone());
                Ok(stored)
            }
            StepBehavior::FailAfter(delay, msg) => {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Err(LeaseError::Api(msg))
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_slow_renewal_then_outage_never_overshoots_renew_deadline() {
    // Production defaults: lease_duration=15s, renew_deadline=10s, retry_period=2s.
    // Acquire at t=0s, then renewal #1 starts at t=2s and takes 5.5s (2.5s get + 3.0s replace),
    // finishing at t=7.5s. API server then becomes unreachable (50ms errors).
    // Leadership MUST be relinquished by t=2.0s + 10.0s = 12.0s (never overshooting to 15.5s/17.5s).
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::FailAfter(
        Duration::from_millis(50),
        "apiserver unreachable".into(),
    )));
    // Initial acquire (t=0s): get=0ms, create=0ms.
    port.push_get(StepBehavior::OkAfter(Duration::ZERO));
    port.push_create(StepBehavior::OkAfter(Duration::ZERO));
    // Slow renewal #1 (starts at t=2s): get=2.5s + replace=3.0s = 5.5s total RPC latency.
    port.push_get(StepBehavior::OkAfter(Duration::from_millis(2500)));
    port.push_replace(StepBehavior::OkAfter(Duration::from_millis(3000)));

    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let shutdown = CancellationToken::new();
    let start = Instant::now();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("initial acquire succeeds");
    assert_eq!(acquired_at.duration_since(start), Duration::ZERO);

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    let total_elapsed = start.elapsed();
    let since_slow_renew_start = total_elapsed.saturating_sub(Duration::from_secs(2));
    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert!(!metrics.is_leader_ready());
    assert!(!metrics.is_ready());
    // Renewal #1 started at t=2s, so deadline is t=12s (10s after renewal #1 started).
    assert_eq!(since_slow_renew_start, Duration::from_secs(10));
    assert_eq!(total_elapsed, Duration::from_secs(12));
    assert!(total_elapsed < Duration::from_secs(15));
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_near_deadline_retry_clamps_sleep_and_never_overshoots() {
    // renew_deadline=5s, retry_period=2s -> retries at t=2s (rem 3s) and t=4s (rem 1s < 2s).
    // Final sleep MUST clamp to 1s so exit happens at exactly t=5.0s, never t=6.0s.
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::FailAfter(
        Duration::ZERO,
        "apiserver down".into(),
    )));
    port.push_get(StepBehavior::OkAfter(Duration::ZERO));
    port.push_create(StepBehavior::OkAfter(Duration::ZERO));

    let mut cfg = LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a");
    cfg.lease_duration = Duration::from_secs(15);
    cfg.renew_deadline = Duration::from_secs(5);
    cfg.retry_period = Duration::from_secs(2);
    let elector = LeaseElector::new(Arc::clone(&port), cfg);

    let shutdown = CancellationToken::new();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("initial acquire succeeds");

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert_eq!(acquired_at.elapsed(), Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_slow_initial_acquisition_counts_against_renew_deadline() {
    // Initial acquire takes 6s (2s get + 4s create), then API becomes unreachable.
    // Because acquired_at is captured BEFORE the winning RPC, remaining renew budget is only 4s,
    // so run_renew_loop MUST exit at acquired_at + 10s (4s after wait_until_acquired returned).
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::FailAfter(
        Duration::ZERO,
        "apiserver down".into(),
    )));
    port.push_get(StepBehavior::OkAfter(Duration::from_secs(2)));
    port.push_create(StepBehavior::OkAfter(Duration::from_secs(4)));

    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let shutdown = CancellationToken::new();
    let start = Instant::now();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("slow initial acquire succeeds");
    assert_eq!(acquired_at.duration_since(start), Duration::ZERO);
    assert_eq!(start.elapsed(), Duration::from_secs(6));

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert_eq!(acquired_at.elapsed(), Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_exits_immediately_when_acquisition_exceeded_renew_deadline() {
    // Initial acquire takes 10.5s (>= 10s renew_deadline).
    // Passing acquired_at into run_renew_loop MUST exit immediately without issuing any renewal RPC.
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::OkAfter(Duration::ZERO)));
    port.push_get(StepBehavior::OkAfter(Duration::from_millis(500)));
    port.push_create(StepBehavior::OkAfter(Duration::from_secs(10)));

    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let shutdown = CancellationToken::new();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("very slow acquire returns pre-RPC Instant");
    assert_eq!(acquired_at.elapsed(), Duration::from_millis(10_500));

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();
    let loop_entered = Instant::now();

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert_eq!(loop_entered.elapsed(), Duration::ZERO);
    assert_eq!(port.replace_call_count(), 0);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_slow_acquisition_recovers_immediately_within_remaining_deadline() {
    // Initial acquire takes 8.5s (4.0s get + 4.5s create), finishing at t=8.5s with only 1.5s left
    // before the 10s renew_deadline (< retry_period=2s). Subsequent renewals are fast (50ms) and
    // succeed. Rather than sleeping 1.5s into deadline expiry, the loop renews immediately at
    // t=8.5s and cleanly keeps leadership until shutdown at t=13s.
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::OkAfter(
        Duration::from_millis(25),
    )));
    port.push_get(StepBehavior::OkAfter(Duration::from_millis(4000)));
    port.push_create(StepBehavior::OkAfter(Duration::from_millis(4500)));

    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let shutdown = CancellationToken::new();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("slow initial acquire succeeds");
    assert_eq!(acquired_at.elapsed(), Duration::from_millis(8500));

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();

    let shutdown_trigger = shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        shutdown_trigger.cancel();
    });

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    assert_eq!(exit, LeaderLoopExit::ShutdownRequested);
    assert!(!controller_cancel.is_cancelled());
    assert!(metrics.is_leader());
    assert!(port.replace_call_count() >= 2);
}

#[tokio::test(start_paused = true)]
async fn lease_renew_loop_bounds_hanging_rpc_to_remaining_renew_deadline() {
    // Acquire at t=0s, then renewal #1 at t=2s hangs for 30s.
    // The RPC timeout MUST be bounded by remaining=8s so leadership is relinquished at exactly t=10s.
    let port = Arc::new(DelayedLeasePort::new(StepBehavior::OkAfter(
        Duration::from_secs(30),
    )));
    port.push_get(StepBehavior::OkAfter(Duration::ZERO));
    port.push_create(StepBehavior::OkAfter(Duration::ZERO));

    let elector = LeaseElector::new(
        Arc::clone(&port),
        LeaseConfig::new("agistack-operator-leader", "op-ns", "pod-a"),
    );

    let shutdown = CancellationToken::new();
    let acquired_at = elector
        .wait_until_acquired(&shutdown)
        .await
        .expect("initial acquire succeeds");

    let metrics = Arc::new(OperatorMetrics::new());
    metrics.set_leader(true);
    let controller_cancel = CancellationToken::new();

    let exit = elector
        .run_renew_loop(
            acquired_at,
            Arc::clone(&metrics),
            shutdown,
            controller_cancel.clone(),
        )
        .await;

    assert_eq!(exit, LeaderLoopExit::LostLeadership);
    assert!(controller_cancel.is_cancelled());
    assert!(!metrics.is_leader());
    assert_eq!(acquired_at.elapsed(), Duration::from_secs(10));
}
