//! Reversible LIFO effect cleanup stack inspired by Cordis `_EffectStack`.
//!
//! Every capability registration, waterfall hook, event listener, or volatile
//! subscription pushes a disposer onto its owning `Fiber`'s `EffectStack`.
//! Disposing the stack unwinds all resources in strict reverse registration
//! order, even if an earlier initialization step partially succeeded.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;

pub type SyncDisposer = Box<dyn FnOnce() + Send + 'static>;
pub type AsyncDisposer = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send + 'static>;

enum Disposer {
    Sync(SyncDisposer),
    Async(AsyncDisposer),
}

/// Thread-safe, reversible LIFO disposal stack.
#[derive(Clone, Default)]
pub struct EffectStack {
    inner: Arc<Mutex<Vec<Disposer>>>,
}

impl std::fmt::Debug for EffectStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.inner.lock().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("EffectStack")
            .field("pending", &len)
            .finish()
    }
}

impl EffectStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Register a synchronous cleanup callback.
    pub fn push_sync(&self, disposer: impl FnOnce() + Send + 'static) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.push(Disposer::Sync(Box::new(disposer)));
        }
    }

    /// Register an asynchronous cleanup callback.
    pub fn push_async<F>(&self, disposer: impl FnOnce() -> F + Send + 'static)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        if let Ok(mut guard) = self.inner.lock() {
            guard.push(Disposer::Async(Box::new(move || Box::pin(disposer()))));
        }
    }

    /// Unwind all registered disposers in strict LIFO order.
    pub async fn dispose(&self) {
        let items = {
            match self.inner.lock() {
                Ok(mut guard) => std::mem::take(&mut *guard),
                Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
            }
        };
        for item in items.into_iter().rev() {
            match item {
                Disposer::Sync(f) => f(),
                Disposer::Async(f) => f().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        futures::executor::block_on(stack.dispose());
        assert!(stack.is_empty());
        assert_eq!(*order.lock().unwrap(), vec!["third", "second", "first"]);
    }
}
