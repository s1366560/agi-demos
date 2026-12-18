//! Reversible LIFO effect cleanup stack inspired by Cordis `_EffectStack`.
//!
//! Every capability registration, waterfall hook, event listener, or volatile
//! subscription pushes a disposer onto its owning `Fiber`'s `EffectStack`.
//! Disposing the stack unwinds all resources in strict reverse registration
//! order, even if an earlier initialization step partially succeeded.
//!
//! Features:
//! - Explicit lifecycle state machine (`Active -> Disposing -> Disposed`).
//! - Post-dispose guard (`try_push_*` rejects after dispose; `push_sync` runs
//!   immediately so synchronous cleanup is never silently leaked).
//! - Idempotent [`EffectHandle::unlink`] so short-lived child scopes and fibers
//!   detach from parent stacks upon early disposal without leaking closures.
//! - Quiescent concurrent `dispose()`: callers arriving while disposal is in
//!   flight await completion before returning.

use std::sync::{Arc, Mutex};

use futures::channel::oneshot;
use futures::future::BoxFuture;

pub type SyncDisposer = Box<dyn FnOnce() + Send + 'static>;
pub type AsyncDisposer = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send + 'static>;

/// Lifecycle state of an [`EffectStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectState {
    Active,
    Disposing,
    Disposed,
}

enum Disposer {
    Registration(Arc<dyn Fn() + Send + Sync>),
    Sync(SyncDisposer),
    Async(AsyncDisposer),
}

struct DisposerEntry {
    id: u64,
    disposer: Disposer,
}

struct EffectStackInner {
    state: EffectState,
    next_id: u64,
    entries: Vec<DisposerEntry>,
    waiters: Vec<oneshot::Sender<()>>,
}

impl Default for EffectStackInner {
    fn default() -> Self {
        Self {
            state: EffectState::Active,
            next_id: 1,
            entries: Vec::new(),
            waiters: Vec::new(),
        }
    }
}

/// Handle to a single registered disposer on an [`EffectStack`].
///
/// Calling [`EffectHandle::unlink`] removes the disposer without executing it,
/// preventing unbounded closure retention on long-lived parent scopes when
/// child fibers or session scopes dispose early.
#[derive(Clone, Default)]
pub struct EffectHandle {
    inner: Option<(Arc<Mutex<EffectStackInner>>, u64)>,
}

impl std::fmt::Debug for EffectHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectHandle")
            .field("active", &self.is_active())
            .finish()
    }
}

impl EffectHandle {
    /// Create an already-inactive handle.
    pub fn inactive() -> Self {
        Self { inner: None }
    }

    /// Returns `true` if this disposer is still pending on its owning stack.
    pub fn is_active(&self) -> bool {
        let Some((stack, id)) = &self.inner else {
            return false;
        };
        let guard = match stack.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.state == EffectState::Active && guard.entries.iter().any(|e| e.id == *id)
    }

    /// Idempotently unlink this disposer from its owning stack without running it.
    /// Returns `true` if the entry was still present and removed.
    pub fn unlink(&self) -> bool {
        let Some((stack, id)) = &self.inner else {
            return false;
        };
        let mut guard = match stack.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(pos) = guard.entries.iter().position(|e| e.id == *id) {
            guard.entries.remove(pos);
            true
        } else {
            false
        }
    }
}

/// Thread-safe, reversible LIFO disposal stack.
#[derive(Clone, Default)]
pub struct EffectStack {
    pub(crate) owner: Option<Arc<str>>,
    inner: Arc<Mutex<EffectStackInner>>,
}

impl std::fmt::Debug for EffectStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (state, len) = match self.inner.lock() {
            Ok(g) => (g.state, g.entries.len()),
            Err(poisoned) => {
                let g = poisoned.into_inner();
                (g.state, g.entries.len())
            }
        };
        f.debug_struct("EffectStack")
            .field("state", &state)
            .field("pending", &len)
            .finish()
    }
}

impl EffectStack {
    pub(crate) fn same_stack(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Only registry-owned, repeatable removals can run on a private draft.
    /// Plugin cleanup stays on the live stack until publication succeeds.
    pub(crate) fn push_registration(&self, remove: impl Fn() + Send + Sync + 'static) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.state != EffectState::Active {
            drop(inner);
            remove();
            return;
        }
        let id = inner.next_id;
        inner.next_id = id.saturating_add(1);
        inner.entries.push(DisposerEntry {
            id,
            disposer: Disposer::Registration(Arc::new(remove)),
        });
    }

    pub(crate) fn detach_registrations(&self) {
        let removals: Vec<_> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .iter()
            .rev()
            .filter_map(|entry| match &entry.disposer {
                Disposer::Registration(remove) => Some(Arc::clone(remove)),
                _ => None,
            })
            .collect();
        for remove in removals {
            remove();
        }
    }

    /// This stack's registry tables were discarded. Never replay its
    /// removals against a later registration of the same row.
    pub(crate) fn forget_registrations(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .retain(|entry| !matches!(entry.disposer, Disposer::Registration(_)));
    }

    pub(crate) fn for_plugin(row: &str) -> Self {
        Self {
            owner: Some(Arc::from(row)),
            ..Self::default()
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> EffectState {
        match self.inner.lock() {
            Ok(g) => g.state,
            Err(poisoned) => poisoned.into_inner().state,
        }
    }

    pub fn is_disposed(&self) -> bool {
        self.state() == EffectState::Disposed
    }

    pub fn len(&self) -> usize {
        match self.inner.lock() {
            Ok(g) => g.entries.len(),
            Err(poisoned) => poisoned.into_inner().entries.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Try to register a synchronous cleanup callback.
    /// Returns `None` without executing if the stack is already disposing or disposed.
    pub fn try_push_sync(&self, disposer: impl FnOnce() + Send + 'static) -> Option<EffectHandle> {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.state != EffectState::Active {
            return None;
        }
        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.entries.push(DisposerEntry {
            id,
            disposer: Disposer::Sync(Box::new(disposer)),
        });
        Some(EffectHandle {
            inner: Some((Arc::clone(&self.inner), id)),
        })
    }

    /// Try to register an asynchronous cleanup callback.
    /// Returns `None` if the stack is already disposing or disposed.
    pub fn try_push_async<F>(
        &self,
        disposer: impl FnOnce() -> F + Send + 'static,
    ) -> Option<EffectHandle>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.state != EffectState::Active {
            return None;
        }
        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.entries.push(DisposerEntry {
            id,
            disposer: Disposer::Async(Box::new(move || Box::pin(disposer()))),
        });
        Some(EffectHandle {
            inner: Some((Arc::clone(&self.inner), id)),
        })
    }

    /// Register a synchronous cleanup callback.
    /// If the stack is already disposing or disposed, executes the disposer immediately
    /// so synchronous resources are never leaked.
    pub fn push_sync(&self, disposer: impl FnOnce() + Send + 'static) -> EffectHandle {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.state != EffectState::Active {
            drop(guard);
            disposer();
            return EffectHandle::inactive();
        }
        let id = guard.next_id;
        guard.next_id = guard.next_id.saturating_add(1);
        guard.entries.push(DisposerEntry {
            id,
            disposer: Disposer::Sync(Box::new(disposer)),
        });
        EffectHandle {
            inner: Some((Arc::clone(&self.inner), id)),
        }
    }

    /// Register an asynchronous cleanup callback.
    /// If the stack is already disposing or disposed, returns an inactive handle.
    pub fn push_async<F>(&self, disposer: impl FnOnce() -> F + Send + 'static) -> EffectHandle
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.try_push_async(disposer)
            .unwrap_or_else(EffectHandle::inactive)
    }

    /// Unwind all registered disposers in strict LIFO order.
    ///
    /// Safe to call multiple times or concurrently: concurrent callers wait
    /// until the active disposal finishes before returning.
    pub async fn dispose(&self) {
        enum DisposeAction {
            Done,
            Wait(oneshot::Receiver<()>),
            Run(Vec<DisposerEntry>),
        }

        let action = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            match guard.state {
                EffectState::Disposed => DisposeAction::Done,
                EffectState::Disposing => {
                    let (tx, rx) = oneshot::channel();
                    guard.waiters.push(tx);
                    DisposeAction::Wait(rx)
                }
                EffectState::Active => {
                    guard.state = EffectState::Disposing;
                    DisposeAction::Run(std::mem::take(&mut guard.entries))
                }
            }
        };

        let items = match action {
            DisposeAction::Done => return,
            DisposeAction::Wait(rx) => {
                let _ = rx.await;
                return;
            }
            DisposeAction::Run(items) => items,
        };

        for entry in items.into_iter().rev() {
            match entry.disposer {
                Disposer::Registration(remove) => remove(),
                Disposer::Sync(f) => f(),
                Disposer::Async(f) => f().await,
            }
        }

        let waiters = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.state = EffectState::Disposed;
            std::mem::take(&mut guard.waiters)
        };
        for tx in waiters {
            let _ = tx.send(());
        }
    }

    /// Synchronously unwind all registered disposers in strict LIFO order when the stack
    /// contains exclusively synchronous disposers (e.g. `HostEventBus::subscribe` handles).
    ///
    /// Returns `true` if the stack is now `Disposed` (either synchronously unwound here or
    /// already disposed). Returns `false` if async disposal is already in flight or if any
    /// registered disposer is asynchronous (in which case the caller should fall back to
    /// [`Self::dispose`], preserving strict LIFO ordering across sync and async disposers).
    pub fn dispose_sync(&self) -> bool {
        let items = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            match guard.state {
                EffectState::Disposed => return true,
                EffectState::Disposing => return false,
                EffectState::Active => {
                    if guard
                        .entries
                        .iter()
                        .any(|e| matches!(e.disposer, Disposer::Async(_)))
                    {
                        return false;
                    }
                    guard.state = EffectState::Disposing;
                    std::mem::take(&mut guard.entries)
                }
            }
        };

        for entry in items.into_iter().rev() {
            match entry.disposer {
                Disposer::Registration(remove) => remove(),
                Disposer::Sync(f) => f(),
                Disposer::Async(_) => unreachable!("checked before synchronous disposal"),
            }
        }

        let waiters = {
            let mut guard = match self.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.state = EffectState::Disposed;
            std::mem::take(&mut guard.waiters)
        };
        for tx in waiters {
            let _ = tx.send(());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn disposes_sync_and_async_effects_in_strict_lifo_order() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let stack = EffectStack::new();

        {
            let o = Arc::clone(&order);
            stack.push_sync(move || o.lock().unwrap().push("first"));
        }
        {
            let o = Arc::clone(&order);
            stack.push_async(move || async move {
                o.lock().unwrap().push("second");
            });
        }
        {
            let o = Arc::clone(&order);
            stack.push_sync(move || o.lock().unwrap().push("third"));
        }

        assert_eq!(stack.len(), 3);
        assert_eq!(stack.state(), EffectState::Active);
        futures::executor::block_on(stack.dispose());
        assert!(stack.is_empty());
        assert_eq!(stack.state(), EffectState::Disposed);
        assert_eq!(*order.lock().unwrap(), vec!["third", "second", "first"]);
    }

    #[test]
    fn handle_unlink_prevents_parent_leak_and_skips_execution() {
        let ran = Arc::new(AtomicBool::new(false));
        let stack = EffectStack::new();

        let ran_clone = Arc::clone(&ran);
        let handle = stack.push_sync(move || {
            ran_clone.store(true, Ordering::SeqCst);
        });
        assert_eq!(stack.len(), 1);
        assert!(handle.is_active());

        assert!(handle.unlink());
        assert!(!handle.unlink());
        assert!(!handle.is_active());
        assert_eq!(stack.len(), 0);

        futures::executor::block_on(stack.dispose());
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn post_dispose_guards_reject_try_push_and_run_push_sync_immediately() {
        let stack = EffectStack::new();
        futures::executor::block_on(stack.dispose());

        assert!(stack.try_push_sync(|| {}).is_none());
        assert!(stack.try_push_async(|| async {}).is_none());

        let immediate = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&immediate);
        let h = stack.push_sync(move || {
            flag.store(true, Ordering::SeqCst);
        });
        assert!(!h.is_active());
        assert!(immediate.load(Ordering::SeqCst));
    }

    #[test]
    fn concurrent_dispose_waits_for_in_flight_quiescence() {
        let finished = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let stack = EffectStack::new();

        let finished_clone = Arc::clone(&finished);
        stack.push_async(move || async move {
            let _ = entered_tx.send(());
            let _ = release_rx.await;
            finished_clone.store(true, Ordering::SeqCst);
        });

        let s1 = stack.clone();
        let s2 = stack.clone();
        let f_check = Arc::clone(&finished);

        futures::executor::block_on(async move {
            let first = s1.dispose();
            let second = async move {
                let _ = entered_rx.await;
                assert_eq!(s2.state(), EffectState::Disposing);
                let waiter = s2.dispose();
                let _ = release_tx.send(());
                waiter.await;
                assert!(f_check.load(Ordering::SeqCst));
            };
            futures::join!(first, second);
        });
        assert!(stack.is_disposed());
    }

    #[test]
    fn dispose_sync_unwinds_sync_disposers_in_lifo_and_defers_async() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let sync_stack = EffectStack::new();
        {
            let o = Arc::clone(&order);
            sync_stack.push_sync(move || o.lock().unwrap().push("first"));
        }
        {
            let o = Arc::clone(&order);
            sync_stack.push_sync(move || o.lock().unwrap().push("second"));
        }
        assert!(sync_stack.dispose_sync());
        assert!(sync_stack.is_disposed());
        assert!(sync_stack.dispose_sync());
        assert_eq!(*order.lock().unwrap(), vec!["second", "first"]);

        let mixed = EffectStack::new();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_c = Arc::clone(&ran);
        mixed.push_sync(move || ran_c.store(true, Ordering::SeqCst));
        mixed.push_async(|| async {});
        assert!(!mixed.dispose_sync());
        assert_eq!(mixed.state(), EffectState::Active);
        assert!(!ran.load(Ordering::SeqCst));
        futures::executor::block_on(mixed.dispose());
        assert!(mixed.is_disposed());
        assert!(ran.load(Ordering::SeqCst));
    }
}
