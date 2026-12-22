//! `coordination.k8s.io/v1 Lease` leader election abstracted behind [`LeasePort`].

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
use kube::api::{Api, PostParams};
use kube::Client;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::metrics::OperatorMetrics;

pub const DEFAULT_LEASE_DURATION: Duration = Duration::from_secs(15);
pub const DEFAULT_RENEW_DEADLINE: Duration = Duration::from_secs(10);
pub const DEFAULT_RETRY_PERIOD: Duration = Duration::from_secs(2);

/// Timing and identity parameters for Kubernetes Lease leader election.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseConfig {
    pub lease_name: String,
    pub lease_namespace: String,
    pub holder_id: String,
    pub lease_duration: Duration,
    pub renew_deadline: Duration,
    pub retry_period: Duration,
}

impl LeaseConfig {
    pub fn new(
        lease_name: impl Into<String>,
        lease_namespace: impl Into<String>,
        holder_id: impl Into<String>,
    ) -> Self {
        Self {
            lease_name: lease_name.into(),
            lease_namespace: lease_namespace.into(),
            holder_id: holder_id.into(),
            lease_duration: DEFAULT_LEASE_DURATION,
            renew_deadline: DEFAULT_RENEW_DEADLINE,
            retry_period: DEFAULT_RETRY_PERIOD,
        }
    }

    fn lease_duration_secs(&self) -> i32 {
        i32::try_from(self.lease_duration.as_secs().max(1)).unwrap_or(15)
    }
}

/// Errors returned by [`LeasePort`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseError {
    Conflict(String),
    NotFound(String),
    Api(String),
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(msg) => write!(f, "lease conflict: {msg}"),
            Self::NotFound(msg) => write!(f, "lease not found: {msg}"),
            Self::Api(msg) => write!(f, "lease API error: {msg}"),
        }
    }
}

impl std::error::Error for LeaseError {}

/// Result of a single [`LeaseElector::try_acquire_or_renew`] evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseOutcome {
    Acquired {
        transitions: i32,
    },
    Renewed {
        transitions: i32,
    },
    HeldByOther {
        holder_id: String,
        expires_at: DateTime<Utc>,
    },
}

/// Why the background leader lease renewal loop terminated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderLoopExit {
    ShutdownRequested,
    LostLeadership,
}

/// Thin async port over `coordination.k8s.io/v1 Lease` CRUD operations.
#[async_trait]
pub trait LeasePort: Send + Sync {
    async fn get_lease(&self, ns: &str, name: &str) -> Result<Option<Lease>, LeaseError>;
    async fn create_lease(&self, ns: &str, lease: &Lease) -> Result<Lease, LeaseError>;
    async fn replace_lease(&self, ns: &str, name: &str, lease: &Lease)
        -> Result<Lease, LeaseError>;
}

/// Production [`LeasePort`] backed by `kube::Client`.
#[derive(Clone)]
pub struct KubeLeasePort {
    client: Client,
}

impl KubeLeasePort {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

fn map_lease_kube_err(err: kube::Error) -> LeaseError {
    match err {
        kube::Error::Api(ref status) if status.is_conflict() || status.is_already_exists() => {
            LeaseError::Conflict(status.message.clone())
        }
        kube::Error::Api(ref status) if status.is_not_found() => {
            LeaseError::NotFound(status.message.clone())
        }
        other => LeaseError::Api(other.to_string()),
    }
}

#[async_trait]
impl LeasePort for KubeLeasePort {
    async fn get_lease(&self, ns: &str, name: &str) -> Result<Option<Lease>, LeaseError> {
        let api: Api<Lease> = Api::namespaced(self.client.clone(), ns);
        api.get_opt(name).await.map_err(map_lease_kube_err)
    }

    async fn create_lease(&self, ns: &str, lease: &Lease) -> Result<Lease, LeaseError> {
        let api: Api<Lease> = Api::namespaced(self.client.clone(), ns);
        api.create(&PostParams::default(), lease)
            .await
            .map_err(map_lease_kube_err)
    }

    async fn replace_lease(
        &self,
        ns: &str,
        name: &str,
        lease: &Lease,
    ) -> Result<Lease, LeaseError> {
        let api: Api<Lease> = Api::namespaced(self.client.clone(), ns);
        api.replace(name, &PostParams::default(), lease)
            .await
            .map_err(map_lease_kube_err)
    }
}

pub(crate) fn utc_to_micro_time(dt: DateTime<Utc>) -> MicroTime {
    let subsec_micros = (dt.timestamp_subsec_nanos().min(999_999_999) / 1_000) * 1_000;
    let nanos = i32::try_from(subsec_micros).unwrap_or(0);
    let ts = k8s_openapi::jiff::Timestamp::new(dt.timestamp(), nanos)
        .unwrap_or(k8s_openapi::jiff::Timestamp::UNIX_EPOCH);
    MicroTime(ts)
}

pub(crate) fn micro_time_to_utc(mt: &MicroTime) -> Option<DateTime<Utc>> {
    let secs = mt.0.as_second();
    let nanos = u32::try_from(mt.0.subsec_nanosecond()).unwrap_or(0);
    DateTime::<Utc>::from_timestamp(secs, nanos)
}

/// Deterministic `coordination.k8s.io/v1 Lease` leader election state machine.
pub struct LeaseElector<P: LeasePort> {
    port: Arc<P>,
    config: LeaseConfig,
}

impl<P: LeasePort> LeaseElector<P> {
    pub fn new(port: Arc<P>, config: LeaseConfig) -> Self {
        Self { port, config }
    }

    pub fn config(&self) -> &LeaseConfig {
        &self.config
    }

    /// Attempt a single CAS-protected lease acquisition or renewal at timestamp `now`.
    pub async fn try_acquire_or_renew(
        &self,
        now: DateTime<Utc>,
    ) -> Result<LeaseOutcome, LeaseError> {
        let ns = &self.config.lease_namespace;
        let name = &self.config.lease_name;
        let duration_secs = self.config.lease_duration_secs();
        let now_mt = utc_to_micro_time(now);

        let Some(mut existing) = self.port.get_lease(ns, name).await? else {
            let lease = Lease {
                metadata: ObjectMeta {
                    name: Some(name.clone()),
                    namespace: Some(ns.clone()),
                    ..Default::default()
                },
                spec: Some(LeaseSpec {
                    holder_identity: Some(self.config.holder_id.clone()),
                    lease_duration_seconds: Some(duration_secs),
                    acquire_time: Some(now_mt.clone()),
                    renew_time: Some(now_mt),
                    lease_transitions: Some(0),
                    ..Default::default()
                }),
            };
            self.port.create_lease(ns, &lease).await?;
            return Ok(LeaseOutcome::Acquired { transitions: 0 });
        };

        let spec = existing.spec.clone().unwrap_or_default();
        let current_holder = spec
            .holder_identity
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty());
        let transitions = spec.lease_transitions.unwrap_or(0);

        if current_holder == Some(self.config.holder_id.as_str()) {
            let mut renewed = spec;
            renewed.holder_identity = Some(self.config.holder_id.clone());
            renewed.lease_duration_seconds = Some(duration_secs);
            if renewed.acquire_time.is_none() {
                renewed.acquire_time = Some(now_mt.clone());
            }
            renewed.renew_time = Some(now_mt);
            renewed.lease_transitions = Some(transitions);
            existing.spec = Some(renewed);
            self.port.replace_lease(ns, name, &existing).await?;
            return Ok(LeaseOutcome::Renewed { transitions });
        }

        if let Some(other_holder) = current_holder {
            let effective_duration = spec
                .lease_duration_seconds
                .filter(|&secs| secs > 0)
                .unwrap_or(duration_secs);
            let last_renew = spec
                .renew_time
                .as_ref()
                .or(spec.acquire_time.as_ref())
                .and_then(micro_time_to_utc);
            if let Some(renew_at) = last_renew {
                let expires_at = renew_at + ChronoDuration::seconds(i64::from(effective_duration));
                if now < expires_at {
                    return Ok(LeaseOutcome::HeldByOther {
                        holder_id: other_holder.to_string(),
                        expires_at,
                    });
                }
            }
        }

        // Either the lease was voluntarily released (`holder_identity` empty) or its
        // `renewTime + leaseDurationSeconds` has elapsed: acquire via CAS `replace`.
        let next_transitions = transitions.saturating_add(1);
        let mut taken = spec;
        taken.holder_identity = Some(self.config.holder_id.clone());
        taken.lease_duration_seconds = Some(duration_secs);
        taken.acquire_time = Some(now_mt.clone());
        taken.renew_time = Some(now_mt);
        taken.lease_transitions = Some(next_transitions);
        existing.spec = Some(taken);
        self.port.replace_lease(ns, name, &existing).await?;
        Ok(LeaseOutcome::Acquired {
            transitions: next_transitions,
        })
    }

    /// Gracefully release leadership on shutdown if and only if we currently hold the Lease.
    ///
    /// Returns `Ok(true)` if the lease was released, or `Ok(false)` if absent or held by another pod.
    pub async fn release(&self, now: DateTime<Utc>) -> Result<bool, LeaseError> {
        let ns = &self.config.lease_namespace;
        let name = &self.config.lease_name;
        let Some(mut existing) = self.port.get_lease(ns, name).await? else {
            return Ok(false);
        };
        let mut spec = existing.spec.clone().unwrap_or_default();
        let current_holder = spec
            .holder_identity
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty());
        if current_holder != Some(self.config.holder_id.as_str()) {
            return Ok(false);
        }

        spec.holder_identity = None;
        spec.acquire_time = None;
        spec.renew_time = Some(utc_to_micro_time(now));
        spec.lease_duration_seconds = Some(1);
        existing.spec = Some(spec);
        self.port.replace_lease(ns, name, &existing).await?;
        Ok(true)
    }

    /// Poll until this replica acquires leadership or `shutdown` is cancelled.
    ///
    /// Returns `Some(attempt_started)` captured immediately before the winning
    /// [`Self::try_acquire_or_renew`] call so [`Self::run_renew_loop`] bounds renewal against the
    /// timestamp written to `Lease.spec.renewTime`, or `None` if shutdown fired first.
    pub async fn wait_until_acquired(&self, shutdown: &CancellationToken) -> Option<Instant> {
        loop {
            if shutdown.is_cancelled() {
                return None;
            }
            let attempt_started = Instant::now();
            let attempt = tokio::select! {
                () = shutdown.cancelled() => return None,
                res = self.try_acquire_or_renew(Utc::now()) => res,
            };
            match attempt {
                Ok(
                    LeaseOutcome::Acquired { transitions } | LeaseOutcome::Renewed { transitions },
                ) => {
                    tracing::info!(
                        lease = %self.config.lease_name,
                        namespace = %self.config.lease_namespace,
                        holder = %self.config.holder_id,
                        transitions,
                        "acquired leader election lease"
                    );
                    return Some(attempt_started);
                }
                Ok(LeaseOutcome::HeldByOther {
                    holder_id,
                    expires_at,
                }) => {
                    tracing::debug!(
                        lease = %self.config.lease_name,
                        namespace = %self.config.lease_namespace,
                        current_holder = %holder_id,
                        expires_at = %expires_at.to_rfc3339(),
                        "leader lease held by another replica; staying standby"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        lease = %self.config.lease_name,
                        namespace = %self.config.lease_namespace,
                        holder = %self.config.holder_id,
                        error = %err,
                        "failed to acquire leader lease; retrying"
                    );
                }
            }

            tokio::select! {
                () = shutdown.cancelled() => return None,
                () = tokio::time::sleep(self.config.retry_period) => {}
            }
        }
    }

    /// Continuously renew leadership until `shutdown` fires or leadership is lost.
    ///
    /// `acquired_at` MUST be captured immediately before the winning lease write so that
    /// `renew_deadline` is strictly enforced from the timestamp persisted in `Lease.spec.renewTime`
    /// without overshooting via slow RPC latency or unbounded `retry_period` sleeps.
    ///
    /// On lease loss or renewal deadline expiration, immediately clears `metrics.set_leader(false)`
    /// and cancels `controller_cancel` so reconciliation stops before another replica takes over.
    pub async fn run_renew_loop(
        &self,
        acquired_at: Instant,
        metrics: Arc<OperatorMetrics>,
        shutdown: CancellationToken,
        controller_cancel: CancellationToken,
    ) -> LeaderLoopExit {
        let mut last_renewed = acquired_at;
        let mut last_attempt_failed = false;

        loop {
            if shutdown.is_cancelled() {
                return LeaderLoopExit::ShutdownRequested;
            }

            let remaining = self
                .config
                .renew_deadline
                .saturating_sub(last_renewed.elapsed());
            if remaining.is_zero() {
                return self.relinquish_on_loss(
                    &metrics,
                    &controller_cancel,
                    "leader lease renewal deadline exceeded",
                );
            }

            // On failure, back off by `retry_period` clamped to `remaining`. On success, wait only
            // the time remaining until `last_renewed + retry_period` (clamped to `remaining`) so
            // a slow successful RPC never sleeps past the remaining renewal budget.
            let wait_dur = if last_attempt_failed {
                remaining.min(self.config.retry_period)
            } else {
                let until_next_tick = self
                    .config
                    .retry_period
                    .saturating_sub(last_renewed.elapsed());
                remaining.min(until_next_tick)
            };

            if !wait_dur.is_zero() {
                tokio::select! {
                    () = shutdown.cancelled() => return LeaderLoopExit::ShutdownRequested,
                    () = tokio::time::sleep(wait_dur) => {}
                }
            }

            let remaining = self
                .config
                .renew_deadline
                .saturating_sub(last_renewed.elapsed());
            if remaining.is_zero() {
                return self.relinquish_on_loss(
                    &metrics,
                    &controller_cancel,
                    "leader lease renewal deadline exceeded",
                );
            }

            let attempt_started = Instant::now();
            let outcome = tokio::select! {
                () = shutdown.cancelled() => return LeaderLoopExit::ShutdownRequested,
                res = tokio::time::timeout(remaining, self.try_acquire_or_renew(Utc::now())) => res,
            };

            match outcome {
                Ok(Ok(LeaseOutcome::Renewed { .. } | LeaseOutcome::Acquired { .. })) => {
                    last_renewed = attempt_started;
                    last_attempt_failed = false;
                    if last_renewed.elapsed() >= self.config.renew_deadline {
                        return self.relinquish_on_loss(
                            &metrics,
                            &controller_cancel,
                            "leader lease renewal completed after renew deadline",
                        );
                    }
                }
                Ok(Ok(LeaseOutcome::HeldByOther { holder_id, .. })) => {
                    return self.relinquish_on_loss(
                        &metrics,
                        &controller_cancel,
                        &format!("leader lease taken over by '{holder_id}'"),
                    );
                }
                Ok(Err(err)) => {
                    last_attempt_failed = true;
                    tracing::warn!(
                        lease = %self.config.lease_name,
                        namespace = %self.config.lease_namespace,
                        holder = %self.config.holder_id,
                        error = %err,
                        "failed to renew leader lease"
                    );
                    if last_renewed.elapsed() >= self.config.renew_deadline {
                        return self.relinquish_on_loss(
                            &metrics,
                            &controller_cancel,
                            "leader lease renewal deadline exceeded after repeated errors",
                        );
                    }
                }
                Err(_) => {
                    return self.relinquish_on_loss(
                        &metrics,
                        &controller_cancel,
                        "leader lease renewal timed out past renew deadline",
                    );
                }
            }
        }
    }

    fn relinquish_on_loss(
        &self,
        metrics: &OperatorMetrics,
        controller_cancel: &CancellationToken,
        reason: &str,
    ) -> LeaderLoopExit {
        tracing::error!(
            lease = %self.config.lease_name,
            namespace = %self.config.lease_namespace,
            holder = %self.config.holder_id,
            reason,
            "lost leader election; halting controllers"
        );
        metrics.set_leader(false);
        metrics.mark_shutting_down();
        controller_cancel.cancel();
        LeaderLoopExit::LostLeadership
    }
}
