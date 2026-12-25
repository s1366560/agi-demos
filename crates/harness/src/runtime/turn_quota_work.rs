//! Active parent-work tracking, cooperative whole-parent wait yielding, and
//! external subagent quota execution for [`TurnQuotaHandle`].

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::ports::CoreResult;

use super::{
    LeaseSlotState, TurnQuotaGuard, TurnQuotaHandle, TurnQuotaPort, CURRENT_TURN_QUOTA,
    CURRENT_WORK_SLOT,
};
use crate::runtime::HarnessRuntime;
use tokio::sync::Notify;

/// Ensures an already-detached reservation ID is still released even if the
/// caller future is cancelled mid-`release_turn_reservation(...).await`.
struct CancelSafeRelease {
    port: Arc<dyn TurnQuotaPort>,
    notify: Arc<Notify>,
    reservation_id: Option<String>,
}

impl CancelSafeRelease {
    async fn run(port: Arc<dyn TurnQuotaPort>, notify: Arc<Notify>, reservation_id: String) {
        let mut guard = Self {
            port: Arc::clone(&port),
            notify: Arc::clone(&notify),
            reservation_id: Some(reservation_id.clone()),
        };
        port.release_turn_reservation(&reservation_id).await;
        guard.reservation_id = None;
        notify.notify_waiters();
    }
}

impl Drop for CancelSafeRelease {
    fn drop(&mut self) {
        if let Some(res_id) = self.reservation_id.take() {
            let port = Arc::clone(&self.port);
            let notify = Arc::clone(&self.notify);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    port.release_turn_reservation(&res_id).await;
                    notify.notify_waiters();
                });
            }
        }
    }
}

/// RAII token tracking one active non-waiting unit of parent tool or PTC work.
pub(crate) struct TurnWorkGuard {
    handle: Arc<TurnQuotaHandle>,
    slot_active: Arc<AtomicBool>,
    armed: bool,
}

impl TurnWorkGuard {
    fn new(handle: Arc<TurnQuotaHandle>) -> Self {
        Self {
            handle,
            slot_active: Arc::new(AtomicBool::new(true)),
            armed: true,
        }
    }

    fn slot_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.slot_active)
    }

    /// Atomically release this active work unit and suspend the parent quota
    /// reservation if all remaining in-flight parent calls are waiting on children.
    pub(crate) async fn finish(mut self) {
        let _tx = self.handle.transition_lock.lock().await;
        let released_id = {
            let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
            if !self.armed {
                None
            } else {
                self.armed = false;
                let _ = self.slot_active.swap(false, Ordering::SeqCst);
                guard.active_work = guard.active_work.saturating_sub(1);
                if guard.active_work == 0 && guard.waiting_calls > 0 {
                    guard.suspend_active_slot()
                } else {
                    None
                }
            }
        };
        if let Some(res_id) = released_id {
            self.handle.release_reservation_cancel_safe(res_id).await;
        }
    }
}

impl Drop for TurnWorkGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let _ = self.slot_active.swap(false, Ordering::SeqCst);
        let should_suspend = {
            let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_work = guard.active_work.saturating_sub(1);
            guard.active_work == 0
                && guard.waiting_calls > 0
                && matches!(guard.slot, LeaseSlotState::Active(_))
        };
        if should_suspend {
            let handle = Arc::clone(&self.handle);
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    handle.suspend_if_all_waiting().await;
                });
            }
        }
    }
}

struct WaitGuard {
    handle: Arc<TurnQuotaHandle>,
    claimed_slot: Option<Arc<AtomicBool>>,
    armed: bool,
}

impl WaitGuard {
    async fn exit_and_resume(mut self, cancel: Option<&LoopCancellation>) -> CoreResult<()> {
        let _tx = self.handle.transition_lock.lock().await;
        {
            let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.armed {
                self.armed = false;
                let restored_work = if let Some(slot) = self.claimed_slot.take() {
                    slot.store(true, Ordering::SeqCst);
                    true
                } else {
                    false
                };
                guard.waiting_calls = guard.waiting_calls.saturating_sub(1);
                if restored_work {
                    guard.active_work = guard.active_work.saturating_add(1);
                }
            }
        }
        self.handle.ensure_active_locked(cancel).await
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let restored_work = if let Some(slot) = self.claimed_slot.take() {
            slot.store(true, Ordering::SeqCst);
            true
        } else {
            false
        };
        let mut guard = self.handle.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.waiting_calls = guard.waiting_calls.saturating_sub(1);
        if restored_work {
            guard.active_work = guard.active_work.saturating_add(1);
        }
    }
}

impl TurnQuotaHandle {
    pub(super) async fn release_reservation_cancel_safe(&self, res_id: String) {
        CancelSafeRelease::run(Arc::clone(&self.port), Arc::clone(&self.notify), res_id).await;
    }

    /// Verify the turn holds an active reservation (re-acquiring if suspended)
    /// and pin one active work unit so concurrent sibling waits cannot yield
    /// the parent reservation while this work is executing.
    pub(crate) async fn begin_active_work(
        self: &Arc<Self>,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<TurnWorkGuard> {
        let _tx = self.transition_lock.lock().await;
        self.ensure_active_locked(cancel).await?;
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active_work = guard.active_work.saturating_add(1);
        }
        Ok(TurnWorkGuard::new(Arc::clone(self)))
    }

    /// Suspend the active reservation only if every in-flight parent activity
    /// is currently waiting on a child subagent.
    pub(crate) async fn suspend_if_all_waiting(&self) {
        let _tx = self.transition_lock.lock().await;
        let released_id = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.active_work == 0 && guard.waiting_calls > 0 {
                guard.suspend_active_slot()
            } else {
                None
            }
        };
        if let Some(res_id) = released_id {
            self.release_reservation_cancel_safe(res_id).await;
        }
    }

    async fn enter_wait(self: &Arc<Self>, work_slot: Option<Arc<AtomicBool>>) -> WaitGuard {
        let _tx = self.transition_lock.lock().await;
        let (wait_guard, released_id) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let claimed_slot = work_slot.filter(|slot| {
                slot.compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            });
            if claimed_slot.is_some() {
                guard.active_work = guard.active_work.saturating_sub(1);
            }
            guard.waiting_calls = guard.waiting_calls.saturating_add(1);
            let released = if guard.active_work == 0 {
                guard.suspend_active_slot()
            } else {
                None
            };
            (
                WaitGuard {
                    handle: Arc::clone(self),
                    claimed_slot,
                    armed: true,
                },
                released,
            )
        };
        if let Some(res_id) = released_id {
            self.release_reservation_cancel_safe(res_id).await;
        }
        wait_guard
    }
}

/// Capture the active turn's [`TurnQuotaHandle`] (if any) so execution-scoped
/// async callbacks (such as EventBus PTC nested tool callbacks) inherit it.
pub(crate) fn current_turn_quota() -> Option<Arc<TurnQuotaHandle>> {
    CURRENT_TURN_QUOTA.try_with(Arc::clone).ok()
}

/// Scope an optional active [`TurnQuotaHandle`] into the current turn task so nested
/// subagent wait calls and tool executions coordinate quota reservations accurately.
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
    let current = current_turn_quota();
    match current {
        Some(handle) => handle.ensure_active(cancel).await,
        None => Ok(()),
    }
}

/// Execute one parent tool or PTC invocation while pinning active parent work on
/// the current [`TurnQuotaHandle`]. Guarantees an active reservation before starting
/// and prevents concurrent sibling waits from releasing the parent reservation while
/// this invocation is in flight.
pub(crate) async fn run_tool_work<F, T>(cancel: Option<&LoopCancellation>, fut: F) -> CoreResult<T>
where
    F: Future<Output = CoreResult<T>>,
{
    let Some(handle) = current_turn_quota() else {
        return fut.await;
    };
    let guard = handle.begin_active_work(cancel).await?;
    let slot = guard.slot_flag();
    let outcome = CURRENT_WORK_SLOT.scope(slot, fut).await;
    guard.finish().await;
    outcome
}

/// Cooperatively yield the caller parent turn's active quota slot while blocking on a
/// child subagent **only when no other parent work (sibling tools or `run_code`) is in
/// flight**, then re-verify authorization and acquire a fresh reservation upon wake.
pub(crate) async fn await_with_parent_yield<F, T>(
    caller_session_id: &str,
    expected_tenant: Option<&str>,
    cancel: Option<&LoopCancellation>,
    fut: F,
) -> CoreResult<T>
where
    F: Future<Output = CoreResult<T>>,
{
    let matching =
        current_turn_quota().filter(|h| h.matches_caller(caller_session_id, expected_tenant));
    let Some(handle) = matching else {
        return fut.await;
    };
    let work_slot = CURRENT_WORK_SLOT.try_with(Arc::clone).ok();
    let wait_guard = handle.enter_wait(work_slot).await;
    let outcome = fut.await;
    wait_guard.exit_and_resume(cancel).await?;
    outcome
}

/// Scope `turn_quota` around `fut` and deterministically release `turn_lease` then `turn_quota`.
pub(crate) async fn run_with_turn_guards<F, T>(
    turn_lease: Option<super::super::lease_fence::TurnLeaseGuard>,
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
    spec: super::super::subagent_storage::ChildExecSpec,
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
