//! Wasm32-clean cooperative cancellation token with callback hooks and parent-child cascading.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

type CancelCallback = Box<dyn FnOnce() + Send + 'static>;

struct LoopCancellationState {
    cancelled: AtomicBool,
    next_id: AtomicU64,
    /// `Some(map)` while active; `None` once `cancel()` has drained and locked out future callbacks.
    callbacks: Mutex<Option<BTreeMap<u64, CancelCallback>>>,
}

/// Runtime-agnostic cooperative cancellation flag (zero tokio / wasm32-clean).
#[derive(Clone)]
pub struct LoopCancellation {
    inner: Arc<LoopCancellationState>,
}

/// RAII deregistration guard returned by [`LoopCancellation::on_cancel_guard`].
/// Dropping the guard before cancellation removes the callback so long-lived turns
/// executing many steps and tools never accumulate stale registrations.
pub struct CancelRegistration {
    inner: Option<(Weak<LoopCancellationState>, u64)>,
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        if let Some((inner, id)) = self.inner.take() {
            let Some(inner) = inner.upgrade() else { return };
            // Captures may own registrations of their own. Drop them only
            // after unlocking, including when removing a child link.
            let removed = {
                let mut guard = inner.callbacks.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_mut().and_then(|map| map.remove(&id))
            };
            drop(removed);
        }
    }
}

impl Default for LoopCancellation {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LoopCancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopCancellation")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl LoopCancellation {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(LoopCancellationState {
                cancelled: AtomicBool::new(false),
                next_id: AtomicU64::new(1),
                callbacks: Mutex::new(Some(BTreeMap::new())),
            }),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Run a cancellation-safe future. Stop wins a simultaneous completion.
    /// Do not race a durable write or a side effect that needs reconciliation.
    pub async fn until_cancelled<T>(
        &self,
        work: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        use futures::future::{select, Either};
        let (send, stopped) = futures::channel::oneshot::channel();
        let _registration = self.on_cancel_guard(move || {
            let _ = send.send(());
        });
        futures::pin_mut!(work);
        match select(stopped, work).await {
            Either::Right((result, _)) if !self.is_cancelled() => Some(result),
            _ => None,
        }
    }

    /// Idempotently mark cancelled and invoke all registered callbacks strictly outside
    /// the internal mutex so re-entrant calls to `cancel()`, `on_cancel()`, or
    /// `CancelRegistration::drop()` never deadlock.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        let pending = {
            let mut guard = self
                .inner
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        if let Some(map) = pending {
            for (_, cb) in map {
                cb();
            }
        }
    }

    /// Register a fire-and-forget cancellation callback. If already cancelled,
    /// executes `f` immediately outside the lock.
    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) {
        let mut reg = self.on_cancel_guard(f);
        reg.inner = None;
    }

    /// Register a cancellation callback with RAII deregistration on drop.
    /// If already cancelled, invokes `f` immediately outside the lock and returns an inert guard.
    pub fn on_cancel_guard(&self, f: impl FnOnce() + Send + 'static) -> CancelRegistration {
        if self.is_cancelled() {
            f();
            return CancelRegistration { inner: None };
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let maybe_cb = {
            let mut guard = self
                .inner
                .callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(map) => {
                    map.insert(id, Box::new(f));
                    None
                }
                None => Some(f),
            }
        };
        if let Some(cb) = maybe_cb {
            cb();
            return CancelRegistration { inner: None };
        }
        CancelRegistration {
            inner: Some((Arc::downgrade(&self.inner), id)),
        }
    }

    /// Create a child cancellation token that cancels whenever `self` cancels.
    /// Unidirectional: cancelling the child never cancels `self`.
    pub fn child(&self) -> Self {
        let child = Self::new();
        self.link_child(&child);
        child
    }

    /// Link an existing `child` so cancelling `self` cascades to `child`.
    /// Uses a `Weak` reference so dropped children are not kept alive by the parent.
    pub fn link_child(&self, child: &Self) {
        if self.is_cancelled() {
            child.cancel();
            return;
        }
        let weak = Arc::downgrade(&child.inner);
        let registration = self.on_cancel_guard(move || {
            if let Some(inner) = weak.upgrade() {
                Self { inner }.cancel();
            }
        });
        // The child owns a weak registration. Finishing it releases the
        // parent's observer without keeping either token alive.
        child.on_cancel(move || drop(registration));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn on_cancel_runs_once_and_runs_immediately_when_already_cancelled() {
        let c = LoopCancellation::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let h1 = Arc::clone(&hits);
        c.on_cancel(move || {
            h1.fetch_add(1, Ordering::SeqCst);
        });
        c.cancel();
        c.cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let h2 = Arc::clone(&hits);
        c.on_cancel(move || {
            h2.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn guard_drop_deregisters_before_cancel() {
        let c = LoopCancellation::new();
        let hits = Arc::new(AtomicUsize::new(0));
        {
            let h = Arc::clone(&hits);
            let _reg = c.on_cancel_guard(move || {
                h.fetch_add(1, Ordering::SeqCst);
            });
        }
        c.cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn reentrant_callback_never_deadlocks() {
        let c = LoopCancellation::new();
        let c_clone = c.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = Arc::clone(&hits);
        c.on_cancel(move || {
            c_clone.cancel();
            let h2 = Arc::clone(&h);
            c_clone.on_cancel(move || {
                h2.fetch_add(1, Ordering::SeqCst);
            });
        });
        c.cancel();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn interrupted_wait_drops_observer_and_never_polls_after_stop() {
        use futures::{
            executor::block_on,
            future::{pending, ready},
        };
        let token = LoopCancellation::new();
        for _ in 0..128 {
            assert_eq!(block_on(token.until_cancelled(ready(1))), Some(1));
        }
        assert!(token
            .inner
            .callbacks
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_empty());
        let wait = token.until_cancelled(pending::<u8>());
        assert_eq!(
            block_on(async { futures::join!(wait, async { token.cancel() }).0 }),
            None
        );
        assert_eq!(
            block_on(token.until_cancelled(async { panic!("polled") })),
            None::<()>
        );
    }

    #[test]
    fn finished_children_release_parent_observers() {
        let parent = LoopCancellation::new();
        for _ in 0..128 {
            drop(parent.child());
            parent.child().cancel();
        }
        assert!(parent
            .inner
            .callbacks
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_empty());
        let child = parent.child();
        let parent_state = Arc::downgrade(&parent.inner);
        drop(parent);
        assert!(parent_state.upgrade().is_none());
        assert!(!child.is_cancelled());
    }

    #[test]
    fn child_cascades_downward_only() {
        let root = LoopCancellation::new();
        let child = root.child();
        let grandchild = child.child();

        grandchild.cancel();
        assert!(grandchild.is_cancelled());
        assert!(!child.is_cancelled());
        assert!(!root.is_cancelled());

        let child2 = root.child();
        let gc2 = child2.child();
        root.cancel();
        assert!(root.is_cancelled());
        assert!(child.is_cancelled());
        assert!(child2.is_cancelled());
        assert!(gc2.is_cancelled());
    }
}
