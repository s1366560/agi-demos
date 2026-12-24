//! Authoritative, renewable per-turn `concurrent_turns` quota admission and cooperative
//! parent-child wait yielding for [`HarnessRuntime`].
//!
//! Unlike HTTP/WS transport-scoped leases, [`TurnQuotaGuard`] lives at the unified business
//! turn execution boundary (`run_locked_turn` and external subagent execution):
//! - Every actively executing turn (HTTP unary/detached, WebSocket, resume, scheduled, or
//!   child subagent) holds an active reservation renewed on a background heartbeat.
//! - If renewal fails, times out, or tenant authorization is revoked mid-turn, the turn's
//!   [`LoopCancellation`] is immediately triggered to fence further execution.
//! - When an active parent turn blocks waiting for a child subagent (`spawn_subagent(wait=true)`
//!   or `wait_subagent`), the parent cooperatively yields and releases its active reservation
//!   before awaiting so low-capacity tenants (e.g. `max_concurrent_turns = 1`) never deadlock
//!   between parent and child. On wake, the parent MUST acquire a brand-new authorized
//!   reservation (fresh idempotency segment) rather than reusing any settled historical receipt.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use tokio::sync::{Mutex as AsyncMutex, Notify};
use uuid::Uuid;

use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

/// Default turn reservation lease duration (5 minutes), matching `DEFAULT_RESERVATION_TTL_MS`.
pub const DEFAULT_TURN_QUOTA_TTL_MS: i64 = 5 * 60 * 1000;

/// Default maximum wait duration for a child subagent or resuming parent waiting on a
/// tenant concurrency slot when `limit > 0`.
pub const DEFAULT_TURN_QUOTA_SLOT_WAIT_MS: u64 = 60_000;

/// Active reservation lease returned by [`TurnQuotaPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnQuotaLease {
    pub reservation_id: String,
    pub lease_expires_at_ms: i64,
}

/// Structured rejection from [`TurnQuotaPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnQuotaRejection {
    /// Tenant is suspended, deprovisioning, or missing from authoritative identity state.
    TenantSuspended(String),
    /// Authoritative `concurrent_turns` cap reached.
    QuotaExceeded { message: String, limit: u64 },
    /// Reservation expired, was already settled, or lost renewal fencing.
    LeaseLost(String),
    /// Fail-closed storage or governance backend error.
    Unavailable(String),
}

impl TurnQuotaRejection {
    pub fn into_core_error(self) -> CoreError {
        match self {
            Self::TenantSuspended(msg) => CoreError::Harness(format!("TENANT_SUSPENDED: {msg}")),
            Self::QuotaExceeded { message, .. } => {
                CoreError::Harness(format!("QUOTA_EXCEEDED: {message}"))
            }
            Self::LeaseLost(msg) => CoreError::Harness(format!("QUOTA_LEASE_LOST: {msg}")),
            Self::Unavailable(msg) => CoreError::Harness(format!("GOVERNANCE_UNAVAILABLE: {msg}")),
        }
    }
}

/// Tuning parameters for [`HarnessRuntime`] turn quota admission and heartbeat renewal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnQuotaConfig {
    pub ttl_ms: i64,
    pub slot_wait_timeout_ms: u64,
}

impl Default for TurnQuotaConfig {
    fn default() -> Self {
        Self {
            ttl_ms: DEFAULT_TURN_QUOTA_TTL_MS,
            slot_wait_timeout_ms: DEFAULT_TURN_QUOTA_SLOT_WAIT_MS,
        }
    }
}

/// Authoritative backend port enforcing tenant active state and renewable `concurrent_turns`
/// reservations across all host replicas.
#[async_trait]
pub trait TurnQuotaPort: Send + Sync {
    /// Verify the tenant is active and atomically reserve 1 `concurrent_turns` slot.
    ///
    /// Implementations MUST fail closed if an idempotency replay references a reservation
    /// that is no longer `active` or whose lease has already expired.
    async fn reserve_turn(
        &self,
        tenant_id: &str,
        resource_ref: &str,
        idempotency_key: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection>;

    /// Extend the active reservation lease while verifying tenant active status.
    async fn renew_turn_reservation(
        &self,
        tenant_id: &str,
        reservation_id: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection>;

    /// Idempotently release an active reservation on turn completion, yield, cancellation, or drop.
    async fn release_turn_reservation(&self, reservation_id: &str);
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

struct ActiveReservation {
    reservation_id: String,
    lease_expires_at_ms: Arc<AtomicI64>,
    lost: Arc<AtomicBool>,
    stop_heartbeat: Arc<AtomicBool>,
    heartbeat: tokio::task::JoinHandle<()>,
    segment: u64,
}

impl ActiveReservation {
    fn stop_and_take_id(self) -> String {
        self.stop_heartbeat.store(true, Ordering::SeqCst);
        self.heartbeat.abort();
        self.reservation_id
    }
}

enum LeaseSlotState {
    Active(ActiveReservation),
    Suspended { next_segment: u64 },
    Released,
}

/// Shared execution-scoped handle for a single turn's `concurrent_turns` lease.
pub(crate) struct TurnQuotaHandle {
    port: Arc<dyn TurnQuotaPort>,
    notify: Arc<Notify>,
    config: TurnQuotaConfig,
    tenant_id: String,
    session_id: String,
    resource_ref: String,
    execution_key: String,
    cancel: LoopCancellation,
    transition_lock: AsyncMutex<()>,
    state: StdMutex<LeaseSlotState>,
}

/// RAII owner releasing the turn's active quota reservation on completion or unexpected drop.
pub(crate) struct TurnQuotaGuard {
    handle: Arc<TurnQuotaHandle>,
}

tokio::task_local! {
    static CURRENT_TURN_QUOTA: Arc<TurnQuotaHandle>;
}

impl TurnQuotaHandle {
    fn spawn_active(
        &self,
        lease: TurnQuotaLease,
        segment: u64,
        effective_ttl: i64,
    ) -> ActiveReservation {
        let lease_expires_at_ms = Arc::new(AtomicI64::new(lease.lease_expires_at_ms));
        let lost = Arc::new(AtomicBool::new(false));
        let stop_heartbeat = Arc::new(AtomicBool::new(false));
        let hb_port = Arc::clone(&self.port);
        let hb_tenant = self.tenant_id.clone();
        let hb_res_id = lease.reservation_id.clone();
        let hb_exp = Arc::clone(&lease_expires_at_ms);
        let hb_lost = Arc::clone(&lost);
        let hb_stop = Arc::clone(&stop_heartbeat);
        let hb_cancel = self.cancel.clone();
        let interval_ms = (effective_ttl / 3).clamp(50, 10_000) as u64;
        let heartbeat = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if hb_stop.load(Ordering::SeqCst) || hb_cancel.is_cancelled() {
                    break;
                }
                let remaining = hb_exp.load(Ordering::SeqCst).saturating_sub(now_ms());
                if remaining <= 0 {
                    if !hb_stop.load(Ordering::SeqCst) {
                        hb_lost.store(true, Ordering::SeqCst);
                        hb_cancel.cancel();
                    }
                    break;
                }
                let renew_fut =
                    hb_port.renew_turn_reservation(&hb_tenant, &hb_res_id, effective_ttl);
                match tokio::time::timeout(Duration::from_millis(remaining as u64), renew_fut).await
                {
                    Ok(Ok(renewed))
                        if renewed.reservation_id == hb_res_id
                            && renewed.lease_expires_at_ms > now_ms() =>
                    {
                        hb_exp.store(renewed.lease_expires_at_ms, Ordering::SeqCst);
                    }
                    _ => {
                        if !hb_stop.load(Ordering::SeqCst) {
                            hb_lost.store(true, Ordering::SeqCst);
                            hb_cancel.cancel();
                        }
                        break;
                    }
                }
            }
        });
        ActiveReservation {
            reservation_id: lease.reservation_id,
            lease_expires_at_ms,
            lost,
            stop_heartbeat,
            heartbeat,
            segment,
        }
    }

    async fn reserve_segment(
        &self,
        segment: u64,
        wait_if_full: bool,
        cancel: &LoopCancellation,
    ) -> CoreResult<TurnQuotaLease> {
        let effective_ttl = self.config.ttl_ms.max(100);
        let deadline =
            Instant::now() + Duration::from_millis(self.config.slot_wait_timeout_ms.max(100));
        let mut attempt: u64 = 0;
        loop {
            if cancel.is_cancelled() {
                return Err(CoreError::Cancelled(
                    "turn cancelled before quota acquisition".into(),
                ));
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let idem_key = if attempt == 0 {
                format!("{}:seg-{segment}", self.execution_key)
            } else {
                format!("{}:seg-{segment}:try-{attempt}", self.execution_key)
            };
            attempt = attempt.saturating_add(1);

            match self
                .port
                .reserve_turn(
                    &self.tenant_id,
                    &self.resource_ref,
                    &idem_key,
                    effective_ttl,
                )
                .await
            {
                Ok(lease) => {
                    if lease.lease_expires_at_ms <= now_ms() {
                        self.port
                            .release_turn_reservation(&lease.reservation_id)
                            .await;
                        self.notify.notify_waiters();
                        return Err(TurnQuotaRejection::LeaseLost(
                            "quota backend returned an already-expired reservation lease".into(),
                        )
                        .into_core_error());
                    }
                    return Ok(lease);
                }
                Err(TurnQuotaRejection::QuotaExceeded { message, limit })
                    if wait_if_full && limit > 0 =>
                {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(
                            TurnQuotaRejection::QuotaExceeded { message, limit }.into_core_error()
                        );
                    }
                    let wait_slice = remaining.min(Duration::from_millis(100));
                    let woke = cancel
                        .until_cancelled(async {
                            tokio::select! {
                                _ = &mut notified => {}
                                _ = tokio::time::sleep(wait_slice) => {}
                            }
                        })
                        .await;
                    if woke.is_none() {
                        return Err(CoreError::Cancelled(
                            "turn cancelled while waiting for quota slot".into(),
                        ));
                    }
                }
                Err(rejection) => return Err(rejection.into_core_error()),
            }
        }
    }

    pub(crate) async fn acquire(
        runtime: &HarnessRuntime,
        port: Arc<dyn TurnQuotaPort>,
        tenant_id: &str,
        session_id: &str,
        attempt_id: Option<&str>,
        wait_if_full: bool,
        cancel: LoopCancellation,
    ) -> CoreResult<TurnQuotaGuard> {
        let norm_tenant = normalize_tenant_id(tenant_id);
        let resource_ref = format!("session/{session_id}");
        let unique = attempt_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
        let execution_key = format!("turn:{norm_tenant}:{session_id}:{unique}");
        let effective_ttl = runtime.turn_quota_config.ttl_ms.max(100);
        let handle = Arc::new(Self {
            port,
            notify: Arc::clone(&runtime.turn_quota_release_notify),
            config: runtime.turn_quota_config,
            tenant_id: norm_tenant,
            session_id: session_id.to_string(),
            resource_ref,
            execution_key,
            cancel: cancel.clone(),
            transition_lock: AsyncMutex::new(()),
            state: StdMutex::new(LeaseSlotState::Released),
        });
        let lease = handle.reserve_segment(0, wait_if_full, &cancel).await?;
        let active = handle.spawn_active(lease, 0, effective_ttl);
        {
            let mut guard = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            *guard = LeaseSlotState::Active(active);
        }
        Ok(TurnQuotaGuard { handle })
    }

    /// Release the currently held active reservation before blocking on a child subagent.
    pub(crate) async fn suspend_for_wait(&self) -> bool {
        let _tx = self.transition_lock.lock().await;
        let released_id = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = std::mem::replace(&mut *guard, LeaseSlotState::Released);
            match prev {
                LeaseSlotState::Active(active) => {
                    let next_segment = active.segment.saturating_add(1);
                    let id = active.stop_and_take_id();
                    *guard = LeaseSlotState::Suspended { next_segment };
                    Some(id)
                }
                other => {
                    *guard = other;
                    None
                }
            }
        };
        if let Some(res_id) = released_id {
            self.port.release_turn_reservation(&res_id).await;
            self.notify.notify_waiters();
            true
        } else {
            false
        }
    }

    /// Ensure the turn holds a valid, unexpired, currently authorized quota lease.
    /// When waking from [`Self::suspend_for_wait`], acquires a brand-new segment reservation
    /// (never reusing historical settled receipts) and re-checks tenant active authorization.
    pub(crate) async fn ensure_active(
        &self,
        extra_cancel: Option<&LoopCancellation>,
    ) -> CoreResult<()> {
        if self.cancel.is_cancelled() || extra_cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled("turn cancelled".into()));
        }
        // Fast path when already active and healthy.
        let fast_active = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            matches!(
                &*guard,
                LeaseSlotState::Active(active)
                    if !active.lost.load(Ordering::SeqCst)
                        && active.lease_expires_at_ms.load(Ordering::SeqCst) > now_ms()
            )
        };
        if fast_active {
            return Ok(());
        }

        let _tx = self.transition_lock.lock().await;
        if self.cancel.is_cancelled() || extra_cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled("turn cancelled".into()));
        }

        enum NextAction {
            AlreadyOk,
            ReleaseExpired(String),
            AcquireSegment(u64),
            AlreadyReleased,
        }

        let action = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                LeaseSlotState::Active(active)
                    if !active.lost.load(Ordering::SeqCst)
                        && active.lease_expires_at_ms.load(Ordering::SeqCst) > now_ms() =>
                {
                    NextAction::AlreadyOk
                }
                LeaseSlotState::Active(_) => {
                    let LeaseSlotState::Active(active) =
                        std::mem::replace(&mut *guard, LeaseSlotState::Released)
                    else {
                        unreachable!()
                    };
                    NextAction::ReleaseExpired(active.stop_and_take_id())
                }
                LeaseSlotState::Suspended { next_segment } => {
                    NextAction::AcquireSegment(*next_segment)
                }
                LeaseSlotState::Released => NextAction::AlreadyReleased,
            }
        };

        match action {
            NextAction::AlreadyOk => Ok(()),
            NextAction::ReleaseExpired(res_id) => {
                self.port.release_turn_reservation(&res_id).await;
                self.notify.notify_waiters();
                self.cancel.cancel();
                Err(TurnQuotaRejection::LeaseLost(
                    "turn quota reservation expired or lost renewal".into(),
                )
                .into_core_error())
            }
            NextAction::AlreadyReleased => Err(CoreError::Cancelled(
                "turn quota reservation already released".into(),
            )),
            NextAction::AcquireSegment(segment) => {
                let wait_cancel = self.cancel.child();
                if let Some(extra) = extra_cancel {
                    extra.link_child(&wait_cancel);
                }
                let effective_ttl = self.config.ttl_ms.max(100);
                let lease = match self.reserve_segment(segment, true, &wait_cancel).await {
                    Ok(lease) => lease,
                    Err(err) => {
                        self.cancel.cancel();
                        return Err(err);
                    }
                };

                let discarded_id = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(&*guard, LeaseSlotState::Suspended { next_segment } if *next_segment == segment)
                        && !self.cancel.is_cancelled()
                        && !extra_cancel.is_some_and(LoopCancellation::is_cancelled)
                    {
                        let active = self.spawn_active(lease, segment, effective_ttl);
                        *guard = LeaseSlotState::Active(active);
                        None
                    } else {
                        Some(lease.reservation_id)
                    }
                };
                if let Some(res_id) = discarded_id {
                    self.port.release_turn_reservation(&res_id).await;
                    self.notify.notify_waiters();
                    return Err(CoreError::Cancelled(
                        "turn cancelled during quota re-acquisition".into(),
                    ));
                }
                Ok(())
            }
        }
    }

    pub(crate) async fn release(&self) {
        let _tx = self.transition_lock.lock().await;
        let released_id = self.take_active_for_release();
        if let Some(res_id) = released_id {
            self.port.release_turn_reservation(&res_id).await;
            self.notify.notify_waiters();
        }
    }

    fn take_active_for_release(&self) -> Option<String> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::mem::replace(&mut *guard, LeaseSlotState::Released);
        match prev {
            LeaseSlotState::Active(active) => Some(active.stop_and_take_id()),
            LeaseSlotState::Suspended { .. } | LeaseSlotState::Released => None,
        }
    }

    fn matches_caller(&self, session_id: &str, expected_tenant: Option<&str>) -> bool {
        if self.session_id != session_id {
            return false;
        }
        match expected_tenant {
            Some(exp) => self.tenant_id == normalize_tenant_id(exp),
            None => true,
        }
    }
}

impl TurnQuotaGuard {
    pub(crate) fn handle(&self) -> Arc<TurnQuotaHandle> {
        Arc::clone(&self.handle)
    }

    pub(crate) async fn release(self) {
        self.handle.release().await;
    }
}

impl Drop for TurnQuotaGuard {
    fn drop(&mut self) {
        if let Some(res_id) = self.handle.take_active_for_release() {
            let port = Arc::clone(&self.handle.port);
            let notify = Arc::clone(&self.handle.notify);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    port.release_turn_reservation(&res_id).await;
                    notify.notify_waiters();
                });
            }
        }
    }
}

/// Scope an optional active [`TurnQuotaHandle`] into the current turn task so nested
/// subagent wait calls can cooperatively yield and re-acquire quota slots.
pub(crate) async fn scope_turn_quota<F, T>(handle: Option<Arc<TurnQuotaHandle>>, fut: F) -> T
where
    F: Future<Output = T>,
{
    match handle {
        Some(h) => CURRENT_TURN_QUOTA.scope(h, fut).await,
        None => fut.await,
    }
}

/// Ensure the currently executing turn (if governed by [`TurnQuotaPort`]) holds a valid,
/// active, unexpired reservation before proceeding to the next LLM step or tool call.
pub(crate) async fn ensure_current_turn_active(
    cancel: Option<&LoopCancellation>,
) -> CoreResult<()> {
    let current = CURRENT_TURN_QUOTA.try_with(Arc::clone).ok();
    match current {
        Some(handle) => handle.ensure_active(cancel).await,
        None => Ok(()),
    }
}

/// Cooperatively yield the caller parent turn's active quota slot while blocking on a
/// child subagent, then re-verify authorization and acquire a fresh reservation upon wake.
pub(crate) async fn await_with_parent_yield<F, T>(
    caller_session_id: &str,
    expected_tenant: Option<&str>,
    cancel: Option<&LoopCancellation>,
    fut: F,
) -> CoreResult<T>
where
    F: Future<Output = CoreResult<T>>,
{
    let matching = CURRENT_TURN_QUOTA
        .try_with(Arc::clone)
        .ok()
        .filter(|h| h.matches_caller(caller_session_id, expected_tenant));
    let Some(handle) = matching else {
        return fut.await;
    };
    let yielded = handle.suspend_for_wait().await;
    let outcome = fut.await;
    if yielded {
        handle.ensure_active(cancel).await?;
    }
    outcome
}

impl HarnessRuntime {
    pub(crate) async fn acquire_turn_quota(
        &self,
        tenant_id: &str,
        session_id: &str,
        attempt_id: Option<&str>,
        depth: u32,
        cancel: &LoopCancellation,
    ) -> CoreResult<Option<TurnQuotaGuard>> {
        let Some(port) = &self.turn_quota else {
            return Ok(None);
        };
        let guard = TurnQuotaHandle::acquire(
            self,
            Arc::clone(port),
            tenant_id,
            session_id,
            attempt_id,
            depth > 0,
            cancel.clone(),
        )
        .await?;
        Ok(Some(guard))
    }

    pub(crate) async fn acquire_turn_quota_with_lease(
        &self,
        tenant_id: &str,
        session_id: &str,
        attempt_id: Option<&str>,
        depth: u32,
        cancel: &LoopCancellation,
        turn_lease: &mut Option<super::lease_fence::TurnLeaseGuard>,
    ) -> CoreResult<Option<TurnQuotaGuard>> {
        match self
            .acquire_turn_quota(tenant_id, session_id, attempt_id, depth, cancel)
            .await
        {
            Ok(guard) => Ok(guard),
            Err(err) => {
                if let Some(lease) = turn_lease.take() {
                    lease.release().await;
                }
                Err(err)
            }
        }
    }
}

/// Scope `turn_quota` around `fut` and deterministically release `turn_lease` then `turn_quota`.
pub(crate) async fn run_with_turn_guards<F, T>(
    turn_lease: Option<super::lease_fence::TurnLeaseGuard>,
    turn_quota: Option<TurnQuotaGuard>,
    fut: F,
) -> T
where
    F: Future<Output = T>,
{
    let quota_handle = turn_quota.as_ref().map(TurnQuotaGuard::handle);
    let outcome = scope_turn_quota(quota_handle, fut).await;
    if let Some(guard) = turn_lease {
        guard.release().await;
    }
    if let Some(guard) = turn_quota {
        guard.release().await;
    }
    outcome
}

/// Execute an external subagent provider turn under the same authoritative `concurrent_turns`
/// admission, renewal heartbeat, and synchronous settlement release as internal subagents.
pub(crate) async fn execute_external_child_with_quota(
    runtime: &HarnessRuntime,
    provider: Arc<dyn agistack_core::agent::subagent::SubagentProvider>,
    spec: super::subagent_storage::ChildExecSpec,
) -> (String, String, bool, u32, u32) {
    let prompt_blocks =
        vec![agistack_core::agent::session::ContentBlock::Text { text: spec.prompt }];
    let caps = agistack_core::agent::subagent::SubagentCapabilities {
        allowed_tools: spec.allowed_tools,
        max_steps: spec.max_steps,
        writable_scopes: spec.writable_scopes,
    };
    let tenant = spec.expected_tenant.as_deref().unwrap_or("default");
    let guard = match runtime
        .acquire_turn_quota(
            tenant,
            &spec.child_session_id,
            Some(&spec.child_session_id),
            1,
            &spec.cancel,
        )
        .await
    {
        Ok(guard) => guard,
        Err(err) if err.is_cancelled() => {
            return (
                "External subagent cancellation requested".into(),
                "aborted".into(),
                true,
                1u32,
                0u32,
            );
        }
        Err(_) => {
            return (
                "External subagent result unconfirmed; verify before retrying".into(),
                "provider_error".into(),
                true,
                1u32,
                0u32,
            );
        }
    };
    let outcome = provider
        .run_external_cancellable(
            &spec.child_session_id,
            &prompt_blocks,
            &caps,
            Some(&spec.cancel),
        )
        .await;
    if let Some(guard) = guard {
        guard.release().await;
    }
    match outcome {
        Ok((summary, stop_reason)) => (summary, stop_reason, false, 1u32, 1u32),
        Err(err) if err.is_cancelled() => (
            "External subagent cancellation requested".into(),
            "aborted".into(),
            true,
            1u32,
            0u32,
        ),
        Err(_) => (
            "External subagent result unconfirmed; verify before retrying".into(),
            "provider_error".into(),
            true,
            1u32,
            0u32,
        ),
    }
}

#[cfg(test)]
#[path = "turn_quota_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "turn_quota_subagent_tests.rs"]
mod subagent_tests;
