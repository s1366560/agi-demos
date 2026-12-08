//! True async `next()` Waterfall middleware pipeline and ordered SerialEvent bus.
//!
//! Unlike flat pre/post hook lists, each middleware in a `Waterfall` owns the
//! `next(input)` continuation: it can inspect or mutate input, short-circuit,
//! run code both before and after the inner handler (e.g. timeouts, tracing,
//! retries, caching), or transform the returned result.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use futures::future::BoxFuture;

/// Continuation passed to each waterfall middleware.
pub type Next<In, Out, Err> =
    Box<dyn FnOnce(In) -> BoxFuture<'static, Result<Out, Err>> + Send + 'static>;

/// Async middleware handler wrapping an inner continuation.
pub type WaterfallMiddleware<In, Out, Err> =
    Arc<dyn Fn(In, Next<In, Out, Err>) -> BoxFuture<'static, Result<Out, Err>> + Send + Sync>;

/// Terminal handler invoked at the core of the waterfall.
pub type WaterfallTerminal<In, Out, Err> =
    Arc<dyn Fn(In) -> BoxFuture<'static, Result<Out, Err>> + Send + Sync>;

struct Entry<H> {
    id: u64,
    priority: i32,
    handler: H,
}

type MiddlewareEntries<In, Out, Err> = Arc<RwLock<Vec<Entry<WaterfallMiddleware<In, Out, Err>>>>>;

/// Composable async `next()` waterfall chain ordered by ascending priority
/// (lower priority runs outermost first; ties preserve registration order).
pub struct Waterfall<In, Out, Err> {
    next_id: AtomicU64,
    entries: MiddlewareEntries<In, Out, Err>,
}

impl<In, Out, Err> Default for Waterfall<In, Out, Err>
where
    In: Send + 'static,
    Out: Send + 'static,
    Err: Send + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<In, Out, Err> Clone for Waterfall<In, Out, Err> {
    fn clone(&self) -> Self {
        let snapshot = self
            .entries
            .read()
            .map(|g| {
                g.iter()
                    .map(|e| Entry {
                        id: e.id,
                        priority: e.priority,
                        handler: Arc::clone(&e.handler),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            next_id: AtomicU64::new(self.next_id.load(Ordering::Relaxed)),
            entries: Arc::new(RwLock::new(snapshot)),
        }
    }
}

impl<In, Out, Err> Waterfall<In, Out, Err>
where
    In: Send + 'static,
    Out: Send + 'static,
    Err: Send + 'static,
{
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            entries: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Register a middleware with priority (default 0; lower runs earlier/outermost).
    /// Returns a disposer closure that removes this exact middleware.
    pub fn use_middleware(
        &self,
        priority: i32,
        middleware: WaterfallMiddleware<In, Out, Err>,
    ) -> impl FnOnce() + Send + 'static {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.entries.write() {
            guard.push(Entry {
                id,
                priority,
                handler: middleware,
            });
            guard.sort_by_key(|e| (e.priority, e.id));
        }
        let entries = Arc::clone(&self.entries);
        move || {
            if let Ok(mut guard) = entries.write() {
                guard.retain(|e| e.id != id);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Execute the waterfall around `terminal`.
    pub async fn run(
        &self,
        input: In,
        terminal: WaterfallTerminal<In, Out, Err>,
    ) -> Result<Out, Err> {
        let chain: Vec<WaterfallMiddleware<In, Out, Err>> = self
            .entries
            .read()
            .map(|g| g.iter().map(|e| Arc::clone(&e.handler)).collect())
            .unwrap_or_default();
        dispatch_chain(chain, 0, input, terminal).await
    }
}

fn dispatch_chain<In, Out, Err>(
    chain: Vec<WaterfallMiddleware<In, Out, Err>>,
    index: usize,
    input: In,
    terminal: WaterfallTerminal<In, Out, Err>,
) -> BoxFuture<'static, Result<Out, Err>>
where
    In: Send + 'static,
    Out: Send + 'static,
    Err: Send + 'static,
{
    Box::pin(async move {
        if index >= chain.len() {
            return terminal(input).await;
        }
        let current = Arc::clone(&chain[index]);
        let next: Next<In, Out, Err> =
            Box::new(move |next_input| dispatch_chain(chain, index + 1, next_input, terminal));
        current(input, next).await
    })
}

/// Ordered asynchronous serial listener bus (`serial` events in Cordis).
pub type SerialListener<T> = Arc<dyn for<'a> Fn(&'a T) -> BoxFuture<'a, ()> + Send + Sync>;

pub struct SerialEvent<T> {
    next_id: AtomicU64,
    listeners: Arc<RwLock<Vec<Entry<SerialListener<T>>>>>,
}

impl<T: Send + Sync + 'static> Default for SerialEvent<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Send + Sync + 'static> SerialEvent<T> {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            listeners: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn on(&self, priority: i32, listener: SerialListener<T>) -> impl FnOnce() + Send + 'static {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.listeners.write() {
            guard.push(Entry {
                id,
                priority,
                handler: listener,
            });
            guard.sort_by_key(|e| (e.priority, e.id));
        }
        let listeners = Arc::clone(&self.listeners);
        move || {
            if let Ok(mut guard) = listeners.write() {
                guard.retain(|e| e.id != id);
            }
        }
    }

    pub async fn emit(&self, payload: &T) {
        let snapshot: Vec<SerialListener<T>> = self
            .listeners
            .read()
            .map(|g| g.iter().map(|e| Arc::clone(&e.handler)).collect())
            .unwrap_or_default();
        for listener in snapshot {
            listener(payload).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waterfall_wraps_around_next_and_respects_priority_and_disposal() {
        let wf: Waterfall<String, String, String> = Waterfall::new();

        let _d1 = wf.use_middleware(
            10,
            Arc::new(|input, next| {
                Box::pin(async move {
                    let out = next(format!("{input}>inner")).await?;
                    Ok(format!("{out}<inner"))
                })
            }),
        );
        let dispose_outer = wf.use_middleware(
            -10,
            Arc::new(|input, next| {
                Box::pin(async move {
                    let out = next(format!("{input}>outer")).await?;
                    Ok(format!("{out}<outer"))
                })
            }),
        );

        let terminal: WaterfallTerminal<String, String, String> =
            Arc::new(|s| Box::pin(async move { Ok(format!("[{s}]")) }));

        let r1 = futures::executor::block_on(wf.run("req".into(), Arc::clone(&terminal))).unwrap();
        assert_eq!(r1, "[req>outer>inner]<inner<outer");

        dispose_outer();
        let r2 = futures::executor::block_on(wf.run("req".into(), terminal)).unwrap();
        assert_eq!(r2, "[req>inner]<inner");
    }

    #[test]
    fn waterfall_allows_short_circuit_without_calling_terminal() {
        let wf: Waterfall<i32, i32, &'static str> = Waterfall::new();
        let _d = wf.use_middleware(
            0,
            Arc::new(|input, next| {
                Box::pin(async move {
                    if input < 0 {
                        return Err("negative blocked");
                    }
                    next(input).await
                })
            }),
        );
        let terminal: WaterfallTerminal<i32, i32, &'static str> =
            Arc::new(|v| Box::pin(async move { Ok(v * 2) }));

        assert_eq!(
            futures::executor::block_on(wf.run(-5, Arc::clone(&terminal))),
            Err("negative blocked")
        );
        assert_eq!(futures::executor::block_on(wf.run(7, terminal)), Ok(14));
    }
}
