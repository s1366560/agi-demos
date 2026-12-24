//! Unified Desktop Hardware & Epoch Arbiter shared across desktop plugins and CUA.
//!
//! Serializes all physical pointer/keyboard execution behind a single async
//! [`tokio::sync::Mutex`] and maintains a strictly monotonic `DesktopEpoch`
//! broadcast over a [`tokio::sync::watch`] channel so any Emergency Stop,
//! Escape hotkey, Tray Stop, human takeover, or plugin revocation immediately
//! halts queued waiters and in-flight physical input, and invalidates pending
//! consent tokens.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use agistack_runtime::DesktopLeaseScope;
use tokio::sync::{watch, Mutex as AsyncMutex, OwnedMutexGuard};

/// Unified hardware mutex, epoch clock, and generation-scoped lease registry.
pub struct DesktopHardwareArbiter {
    epoch: AtomicU64,
    epoch_lock: StdMutex<u64>,
    epoch_tx: watch::Sender<u64>,
    physical_input: Arc<AsyncMutex<()>>,
    leases: StdMutex<HashMap<String, Vec<DesktopLeaseScope>>>,
}

/// Ensures `release_modifiers` always completes BEFORE releasing the shared
/// physical-input mutex, even when the caller's future is dropped or aborted
/// directly (for example via `JoinHandle::abort()` without an epoch bump).
struct DropCleanupGuard<R, RFut>
where
    R: FnOnce() -> RFut + Send + 'static,
    RFut: Future<Output = ()> + Send + 'static,
{
    state: Option<(OwnedMutexGuard<()>, R)>,
}

impl<R, RFut> DropCleanupGuard<R, RFut>
where
    R: FnOnce() -> RFut + Send + 'static,
    RFut: Future<Output = ()> + Send + 'static,
{
    fn new(guard: OwnedMutexGuard<()>, release_modifiers: R) -> Self {
        Self {
            state: Some((guard, release_modifiers)),
        }
    }

    async fn run_and_await(mut self) -> Option<OwnedMutexGuard<()>> {
        let (guard, release_modifiers) = self.state.take()?;
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let handle = rt.spawn(async move {
                release_modifiers().await;
                guard
            });
            handle.await.ok()
        } else {
            release_modifiers().await;
            Some(guard)
        }
    }
}

impl<R, RFut> Drop for DropCleanupGuard<R, RFut>
where
    R: FnOnce() -> RFut + Send + 'static,
    RFut: Future<Output = ()> + Send + 'static,
{
    fn drop(&mut self) {
        if let Some((guard, release_modifiers)) = self.state.take() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    release_modifiers().await;
                    drop(guard);
                });
            }
        }
    }
}

impl Default for DesktopHardwareArbiter {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopHardwareArbiter {
    /// Creates a new arbiter initialized at epoch `1`.
    pub fn new() -> Self {
        let initial_epoch = 1;
        let (epoch_tx, _) = watch::channel(initial_epoch);
        Self {
            epoch: AtomicU64::new(initial_epoch),
            epoch_lock: StdMutex::new(initial_epoch),
            epoch_tx,
            physical_input: Arc::new(AsyncMutex::new(())),
            leases: StdMutex::new(HashMap::new()),
        }
    }

    /// Returns the current monotonic desktop epoch.
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Advances the desktop epoch by 1 and notifies all subscribers.
    pub fn bump_epoch(&self) -> u64 {
        let mut guard = self.epoch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let next = guard.saturating_add(1);
        *guard = next;
        self.epoch.store(next, Ordering::SeqCst);
        self.epoch_tx.send_replace(next);
        next
    }

    /// Subscribes to epoch change notifications.
    pub fn subscribe_epoch(&self) -> watch::Receiver<u64> {
        self.epoch_tx.subscribe()
    }

    /// Acquires the process-wide physical input mutex shared by all desktop actors
    /// (`agistack.cua`, `agistack.opensky`, etc.).
    pub async fn lock_physical_input(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.physical_input).lock_owned().await
    }

    /// Snapshots `DesktopEpoch` BEFORE waiting for `lock_physical_input()`,
    /// aborting immediately if an epoch bump fires while queued on the mutex.
    pub async fn lock_physical_input_with_epoch(
        &self,
    ) -> Result<(OwnedMutexGuard<()>, watch::Receiver<u64>, u64), String> {
        let mut epoch_rx = self.subscribe_epoch();
        let start_epoch = *epoch_rx.borrow_and_update();
        let lock_fut = self.lock_physical_input();
        tokio::pin!(lock_fut);
        let guard = loop {
            tokio::select! {
                biased;
                changed = epoch_rx.changed() => {
                    if changed.is_err() || *epoch_rx.borrow_and_update() != start_epoch {
                        return Err("aborted_by_epoch_bump".into());
                    }
                }
                guard = &mut lock_fut => {
                    if *epoch_rx.borrow_and_update() != start_epoch {
                        return Err("aborted_by_epoch_bump".into());
                    }
                    break guard;
                }
            }
        };
        Ok((guard, epoch_rx, start_epoch))
    }

    /// Registers a generation-tagged lease scope for the owning plugin.
    pub fn register_lease(&self, scope: &DesktopLeaseScope) {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let entries = guard.entry(scope.plugin_id.clone()).or_default();
        if !entries.iter().any(|existing| {
            existing.generation == scope.generation && existing.lease_id == scope.lease_id
        }) {
            entries.push(scope.clone());
        }
    }

    /// Releases all leases tagged with `(plugin_id, generation)`.
    pub fn release_generation(&self, plugin_id: &str, generation: u64) {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entries) = guard.get_mut(plugin_id) {
            entries.retain(|scope| scope.generation != generation);
            if entries.is_empty() {
                guard.remove(plugin_id);
            }
        }
    }

    /// Bumps the desktop epoch and removes every active lease owned by `plugin_id`.
    pub fn revoke_plugin(&self, plugin_id: &str) {
        {
            let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(plugin_id);
        }
        self.bump_epoch();
    }

    /// Returns all currently active leases recorded for `plugin_id`.
    pub fn active_leases_for(&self, plugin_id: &str) -> Vec<DesktopLeaseScope> {
        self.leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Acquires the physical input mutex with pre-lock epoch watching, executes `op`
    /// while racing against `DesktopEpoch` bumps, and always runs `release_modifiers`
    /// in a drop-safe `finally` cleanup path before unlocking physical input.
    pub async fn run_with_epoch_guard<T, F, Fut, R, RFut>(
        &self,
        op: F,
        release_modifiers: R,
    ) -> Result<(T, u64), String>
    where
        F: FnOnce(u64) -> Fut,
        Fut: Future<Output = Result<T, String>>,
        R: FnOnce() -> RFut + Send + 'static,
        RFut: Future<Output = ()> + Send + 'static,
    {
        self.run_with_epoch_guard_and_post(op, release_modifiers, |val, epoch| (val, epoch))
            .await
    }

    /// Like [`Self::run_with_epoch_guard`], but executes `on_ok` synchronously while
    /// the physical input mutex guard is STILL held and AFTER the epoch check passes.
    ///
    /// This lets callers (such as `human_takeover` detection) call `bump_epoch()`
    /// strictly before releasing the mutex so queued waiters never wake and observe
    /// a stale pre-takeover epoch.
    pub async fn run_with_epoch_guard_and_post<T, U, F, Fut, R, RFut, P>(
        &self,
        op: F,
        release_modifiers: R,
        on_ok: P,
    ) -> Result<U, String>
    where
        F: FnOnce(u64) -> Fut,
        Fut: Future<Output = Result<T, String>>,
        R: FnOnce() -> RFut + Send + 'static,
        RFut: Future<Output = ()> + Send + 'static,
        P: FnOnce(T, u64) -> U,
    {
        let (guard, mut epoch_rx, start_epoch) = self.lock_physical_input_with_epoch().await?;
        let cleanup = DropCleanupGuard::new(guard, release_modifiers);
        let outcome = {
            let op_fut = op(start_epoch);
            tokio::pin!(op_fut);
            loop {
                tokio::select! {
                    biased;
                    changed = epoch_rx.changed() => {
                        if changed.is_err() || *epoch_rx.borrow_and_update() != start_epoch {
                            break Err("aborted_by_epoch_bump".into());
                        }
                    }
                    res = &mut op_fut => {
                        if *epoch_rx.borrow_and_update() != start_epoch {
                            break Err("aborted_by_epoch_bump".into());
                        }
                        break res;
                    }
                }
            }
        };
        let _guard = cleanup.run_and_await().await;
        outcome.map(|val| on_ok(val, start_epoch))
    }

    /// Executes chunked physical input with pre-lock epoch watching, checking
    /// `DesktopEpoch` before, during, and after every chunk, and always running
    /// `release_modifiers` in a drop-safe `finally` cleanup path before unlocking.
    pub async fn run_chunked_with_epoch_guard<C, F, Fut, R, RFut>(
        &self,
        chunks: &[C],
        mut on_chunk: F,
        release_modifiers: R,
    ) -> Result<usize, String>
    where
        F: FnMut(&C) -> Fut,
        Fut: Future<Output = Result<(), String>>,
        R: FnOnce() -> RFut + Send + 'static,
        RFut: Future<Output = ()> + Send + 'static,
    {
        let (guard, mut epoch_rx, start_epoch) = self.lock_physical_input_with_epoch().await?;
        let cleanup = DropCleanupGuard::new(guard, release_modifiers);
        let mut executed = 0usize;
        let mut outcome: Result<usize, String> = Ok(0);

        for chunk in chunks {
            if *epoch_rx.borrow_and_update() != start_epoch {
                outcome = Err("aborted_by_epoch_bump".into());
                break;
            }
            let step_fut = on_chunk(chunk);
            tokio::pin!(step_fut);
            let step_result = loop {
                tokio::select! {
                    biased;
                    changed = epoch_rx.changed() => {
                        if changed.is_err() || *epoch_rx.borrow_and_update() != start_epoch {
                            break Err("aborted_by_epoch_bump".into());
                        }
                    }
                    res = &mut step_fut => break res,
                }
            };
            match step_result {
                Ok(()) => {
                    executed += 1;
                    if *epoch_rx.borrow_and_update() != start_epoch {
                        outcome = Err("aborted_by_epoch_bump".into());
                        break;
                    }
                    outcome = Ok(executed);
                }
                Err(err) => {
                    outcome = Err(err);
                    break;
                }
            }
        }

        // Unconditional drop-safe `finally` cleanup releases any held modifiers.
        let _guard = cleanup.run_and_await().await;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::Notify;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arbiter_serializes_concurrent_cua_and_opensky_inputs_and_halts_on_epoch_bump() {
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let trace = Arc::new(Mutex::new(Vec::<String>::new()));
        let first_entered = Arc::new(Notify::new());

        // 1. Concurrent CUA and OpenSky tasks must execute strictly non-interleaved.
        let a1 = Arc::clone(&arbiter);
        let t1 = Arc::clone(&trace);
        let entered1 = Arc::clone(&first_entered);
        let cua_task = tokio::spawn(async move {
            let _guard = a1.lock_physical_input().await;
            entered1.notify_one();
            for i in 0..4 {
                t1.lock().unwrap().push(format!("cua:{i}"));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });

        tokio::time::timeout(Duration::from_secs(5), first_entered.notified())
            .await
            .expect("first task should acquire physical input mutex");

        let a2 = Arc::clone(&arbiter);
        let t2 = Arc::clone(&trace);
        let opensky_task = tokio::spawn(async move {
            let _guard = a2.lock_physical_input().await;
            for i in 0..4 {
                t2.lock().unwrap().push(format!("opensky:{i}"));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });

        cua_task.await.unwrap();
        opensky_task.await.unwrap();

        let recorded = trace.lock().unwrap().clone();
        assert_eq!(recorded.len(), 8);
        assert!(
            recorded[0..4].iter().all(|s| s.starts_with("cua:"))
                && recorded[4..8].iter().all(|s| s.starts_with("opensky:")),
            "expected strictly non-interleaved chunks, got {recorded:?}"
        );

        // 2. External epoch bump while a chunk is suspended mid-await cancels it immediately
        //    and runs `finally` modifier release without executing remaining chunks.
        let held_modifiers = Arc::new(Mutex::new(vec!["Shift".to_string(), "Control".to_string()]));
        let typed = Arc::new(Mutex::new(Vec::<String>::new()));
        let chunk_suspended = Arc::new(Notify::new());
        let chunk_finished_after_await = Arc::new(AtomicBool::new(false));
        let chunks = vec!["chunk-0", "chunk-1", "chunk-2", "chunk-3"];

        let a_run = Arc::clone(&arbiter);
        let typed_ref = Arc::clone(&typed);
        let mods_ref = Arc::clone(&held_modifiers);
        let suspended_tx = Arc::clone(&chunk_suspended);
        let after_flag = Arc::clone(&chunk_finished_after_await);

        let typing_task = tokio::spawn(async move {
            a_run
                .run_chunked_with_epoch_guard(
                    &chunks,
                    |chunk| {
                        let typed_ref = Arc::clone(&typed_ref);
                        let suspended_tx = Arc::clone(&suspended_tx);
                        let after_flag = Arc::clone(&after_flag);
                        let chunk_s = (*chunk).to_string();
                        async move {
                            typed_ref.lock().unwrap().push(chunk_s.clone());
                            if chunk_s == "chunk-1" {
                                suspended_tx.notify_one();
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                after_flag.store(true, AtomicOrdering::SeqCst);
                            }
                            Ok(())
                        }
                    },
                    move || {
                        let mods_ref = Arc::clone(&mods_ref);
                        async move {
                            mods_ref.lock().unwrap().clear();
                        }
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(2), chunk_suspended.notified())
            .await
            .expect("chunk-1 must enter suspended await");
        arbiter.bump_epoch();

        let result = tokio::time::timeout(Duration::from_secs(2), typing_task)
            .await
            .expect("mid-await epoch bump must cancel suspended chunk immediately")
            .unwrap();

        assert_eq!(result, Err("aborted_by_epoch_bump".into()));
        assert!(
            !chunk_finished_after_await.load(AtomicOrdering::SeqCst),
            "suspended chunk must be cancelled before completing its sleep"
        );
        assert_eq!(
            *typed.lock().unwrap(),
            vec!["chunk-0".to_string(), "chunk-1".to_string()],
            "chunks after epoch bump must not execute"
        );
        assert!(
            held_modifiers.lock().unwrap().is_empty(),
            "all held modifiers must be released in finally block"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queued_physical_input_waiter_aborts_on_epoch_bump_without_executing() {
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let holder_guard = arbiter.lock_physical_input().await;

        let queued_ran = Arc::new(AtomicBool::new(false));
        let queued_ran_flag = Arc::clone(&queued_ran);
        let a_queued = Arc::clone(&arbiter);

        let waiter = tokio::spawn(async move {
            a_queued
                .run_with_epoch_guard(
                    |_epoch| {
                        let flag = Arc::clone(&queued_ran_flag);
                        async move {
                            flag.store(true, AtomicOrdering::SeqCst);
                            Ok(())
                        }
                    },
                    || async {},
                )
                .await
        });

        // Give the waiter a moment to subscribe and queue on the mutex.
        tokio::time::sleep(Duration::from_millis(20)).await;
        arbiter.bump_epoch();

        // Waiter must abort immediately even BEFORE holder_guard is dropped!
        let res = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("queued waiter must wake and abort on epoch bump")
            .unwrap();
        assert_eq!(res, Err("aborted_by_epoch_bump".into()));

        drop(holder_guard);
        assert!(
            !queued_ran.load(AtomicOrdering::SeqCst),
            "queued waiter must never execute physical input after epoch bump"
        );
    }

    #[test]
    fn arbiter_lease_lifecycle_and_revoke_bump_epoch() {
        let arbiter = DesktopHardwareArbiter::new();
        let scope_g1 = DesktopLeaseScope {
            plugin_id: "agistack.opensky".into(),
            generation: 1,
            lease_id: "agistack.opensky:1:0".into(),
        };
        let scope_g2 = DesktopLeaseScope {
            plugin_id: "agistack.opensky".into(),
            generation: 2,
            lease_id: "agistack.opensky:2:0".into(),
        };
        arbiter.register_lease(&scope_g1);
        arbiter.register_lease(&scope_g2);
        assert_eq!(arbiter.active_leases_for("agistack.opensky").len(), 2);

        arbiter.release_generation("agistack.opensky", 1);
        assert_eq!(
            arbiter.active_leases_for("agistack.opensky"),
            vec![scope_g2]
        );

        let epoch_before = arbiter.current_epoch();
        arbiter.revoke_plugin("agistack.opensky");
        assert!(arbiter.active_leases_for("agistack.opensky").is_empty());
        assert_eq!(arbiter.current_epoch(), epoch_before + 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborted_future_runs_release_modifiers_before_unlocking_physical_input() {
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let op_entered = Arc::new(Notify::new());
        let release_started = Arc::new(Notify::new());
        let release_gate = Arc::new(Notify::new());
        let release_finished = Arc::new(AtomicBool::new(false));

        let a1 = Arc::clone(&arbiter);
        let entered = Arc::clone(&op_entered);
        let rel_started = Arc::clone(&release_started);
        let rel_gate = Arc::clone(&release_gate);
        let rel_done = Arc::clone(&release_finished);

        let handle = tokio::spawn(async move {
            a1.run_with_epoch_guard(
                move |_epoch| async move {
                    entered.notify_one();
                    std::future::pending::<Result<(), String>>().await
                },
                move || async move {
                    rel_started.notify_one();
                    rel_gate.notified().await;
                    rel_done.store(true, AtomicOrdering::SeqCst);
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(2), op_entered.notified())
            .await
            .expect("op should enter guarded execution");

        // Directly abort the task (matching voice_loop ToolCallCancellation),
        // dropping the future without bumping DesktopEpoch.
        handle.abort();
        let join_err = handle.await.expect_err("task should be cancelled");
        assert!(join_err.is_cancelled());

        // Cleanup must STILL start even though the caller future was dropped.
        tokio::time::timeout(Duration::from_secs(2), release_started.notified())
            .await
            .expect("dropping guarded future must still invoke release_modifiers");

        // Physical input mutex MUST remain locked while cleanup is still running.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), arbiter.lock_physical_input())
                .await
                .is_err(),
            "physical input mutex must not unlock before release_modifiers finishes"
        );
        assert!(!release_finished.load(AtomicOrdering::SeqCst));

        // Let cleanup complete; next waiter may now acquire the mutex and must see cleanup finished.
        release_gate.notify_one();
        let _next_guard =
            tokio::time::timeout(Duration::from_secs(2), arbiter.lock_physical_input())
                .await
                .expect("mutex must unlock promptly once release_modifiers completes");
        assert!(
            release_finished.load(AtomicOrdering::SeqCst),
            "release_modifiers must have completed strictly before physical input unlocked"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborted_chunked_future_runs_release_modifiers_before_unlocking_physical_input() {
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let chunk_entered = Arc::new(Notify::new());
        let release_started = Arc::new(Notify::new());
        let release_gate = Arc::new(Notify::new());
        let release_finished = Arc::new(AtomicBool::new(false));

        let a1 = Arc::clone(&arbiter);
        let entered = Arc::clone(&chunk_entered);
        let rel_started = Arc::clone(&release_started);
        let rel_gate = Arc::clone(&release_gate);
        let rel_done = Arc::clone(&release_finished);

        let handle = tokio::spawn(async move {
            let chunks = vec!["first", "second"];
            a1.run_chunked_with_epoch_guard(
                &chunks,
                move |_chunk| {
                    let entered = Arc::clone(&entered);
                    async move {
                        entered.notify_one();
                        std::future::pending::<Result<(), String>>().await
                    }
                },
                move || async move {
                    rel_started.notify_one();
                    rel_gate.notified().await;
                    rel_done.store(true, AtomicOrdering::SeqCst);
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(2), chunk_entered.notified())
            .await
            .expect("chunked op should enter first chunk");

        handle.abort();
        let join_err = handle.await.expect_err("chunked task should be cancelled");
        assert!(join_err.is_cancelled());

        tokio::time::timeout(Duration::from_secs(2), release_started.notified())
            .await
            .expect("dropping chunked guarded future must still invoke release_modifiers");

        assert!(
            tokio::time::timeout(Duration::from_millis(50), arbiter.lock_physical_input())
                .await
                .is_err(),
            "physical input mutex must stay locked until chunked release_modifiers finishes"
        );

        release_gate.notify_one();
        let _next_guard =
            tokio::time::timeout(Duration::from_secs(2), arbiter.lock_physical_input())
                .await
                .expect("mutex must unlock once chunked cleanup completes");
        assert!(release_finished.load(AtomicOrdering::SeqCst));
    }
}
