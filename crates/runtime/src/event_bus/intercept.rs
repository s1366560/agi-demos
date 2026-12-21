use super::*;
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

fn isolate_interceptor(middleware: EventInterceptor) -> EventInterceptor {
    Arc::new(move |env, next| {
        let backup = env.clone();
        let next_slot: Arc<Mutex<Option<Next<EventEnvelope, Value, RuntimeError>>>> =
            Arc::new(Mutex::new(Some(next)));
        let next_for_mw = Arc::clone(&next_slot);
        let called = Arc::new(AtomicBool::new(false));
        let called_for_mw = Arc::clone(&called);
        let wrapped_next: Next<EventEnvelope, Value, RuntimeError> = Box::new(move |input| {
            let next_for_mw = Arc::clone(&next_for_mw);
            let called_for_mw = Arc::clone(&called_for_mw);
            Box::pin(async move {
                called_for_mw.store(true, Ordering::Release);
                let inner = next_for_mw
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .ok_or_else(|| RuntimeError::Other("interceptor called next twice".into()))?;
                inner(input).await
            })
        });
        let middleware = Arc::clone(&middleware);
        Box::pin(async move {
            let outcome = AssertUnwindSafe(middleware(env, wrapped_next))
                .catch_unwind()
                .await;
            match outcome {
                Ok(Ok(val)) => Ok(val),
                Ok(Err(_)) | Err(_) => {
                    if !called.load(Ordering::Acquire) {
                        let remaining = next_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                        if let Some(remaining) = remaining {
                            return remaining(backup).await;
                        }
                    }
                    Ok(backup.payload)
                }
            }
        })
    })
}

fn guard_middleware(middleware: EventInterceptor, short_circuit: bool) -> EventInterceptor {
    Arc::new(move |env, next| {
        let reached = Arc::new(AtomicBool::new(false));
        let called = Arc::clone(&reached);
        let tenant = env.tenant_id.clone();
        let checked: Next<EventEnvelope, Value, RuntimeError> = Box::new(move |input| {
            Box::pin(async move {
                if input.tenant_id != tenant {
                    return Err(RuntimeError::Other(
                        "interceptor changed event tenant".into(),
                    ));
                }
                let result = next(input).await;
                called.store(true, Ordering::Release);
                result
            })
        });
        let response = middleware(env, checked);
        Box::pin(async move {
            let result = response.await;
            if !short_circuit && result.is_ok() && !reached.load(Ordering::Acquire) {
                return Err(RuntimeError::Other("interceptor did not await next".into()));
            }
            result
        })
    })
}

impl HostEventBus {
    pub fn intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
        middleware: EventInterceptor,
        effects: &EffectStack,
    ) {
        self.intercept_in(&ScopePath::Global, topic, priority, middleware, effects);
    }

    /// Schema 2.0 handlers may short-circuit the pipeline.
    pub fn intercept_in(
        &self,
        scope: &ScopePath,
        topic: impl Into<String>,
        priority: i32,
        middleware: EventInterceptor,
        effects: &EffectStack,
    ) {
        self.intercept_checked_in(scope, topic, priority, true, middleware, effects);
    }

    pub fn intercept_checked_in(
        &self,
        scope: &ScopePath,
        topic: impl Into<String>,
        priority: i32,
        short_circuit: bool,
        middleware: EventInterceptor,
        effects: &EffectStack,
    ) {
        if scope.validate().is_err() {
            return;
        }
        let topic = topic.into();
        let key = (priority, self.next_id.fetch_add(1, Ordering::Relaxed));
        let middleware = guard_middleware(middleware, short_circuit);
        self.inner.edit(|guard| {
            guard
                .layers
                .get_or_default(scope)
                .waterfalls
                .entry(topic.clone())
                .or_default()
                .insert(
                    key,
                    InterceptorEntry {
                        owner: effects.owner.clone(),
                        handler: Arc::clone(&middleware),
                    },
                );
        });
        let inner = Arc::clone(&self.inner);
        let scope = scope.clone();
        effects.push_registration(move || {
            inner.edit(|guard| {
                if let Some(layer) = guard.layers.get_mut(&scope) {
                    if let Some(entries) = layer.waterfalls.get_mut(&topic) {
                        entries.remove(&key);
                    }
                    if layer.waterfalls.get(&topic).is_some_and(|wf| wf.is_empty()) {
                        layer.waterfalls.remove(&topic);
                    }
                }
                guard.prune(&scope);
            });
        });
    }

    pub async fn run_intercept(
        &self,
        envelope: EventEnvelope,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        self.run_intercept_in(&ScopePath::Global, envelope, terminal)
            .await
    }

    pub async fn run_intercept_in(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        self.run_intercept_inner(scope, envelope, terminal, false)
            .await
    }

    /// Run a waterfall interception chain with per-interceptor fault isolation:
    /// if a single plugin interceptor errors or panics, its error is skipped and
    /// the remaining plugins in the chain still receive the prior valid envelope.
    pub async fn run_intercept_resilient_in(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        self.run_intercept_inner(scope, envelope, terminal, true)
            .await
    }

    async fn run_intercept_inner(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
        resilient: bool,
    ) -> RuntimeResult<Value> {
        let binding = self.bind_tenant(scope, &envelope.tenant_id)?;
        binding
            .run(async {
                let env = self.stamp_envelope(envelope);
                let mut audit = self.audit_scope();
                let pipeline = Self::lineage(scope, &env).and_then(|path| {
                    let g = self.inner.read().map_err(bus_poisoned)?;
                    let g = self.execution_view(&g);
                    g.check_mode(&path, &env, DispatchMode::Waterfall)?;
                    audit.private = g.protect(&path, &env, None);
                    // The innermost layer wraps the terminal first. Snapshot every layer
                    // under one read lock before invoking any user-supplied middleware.
                    let mut run = terminal;
                    for chain in path
                        .iter()
                        .filter_map(|s| g.layers.get(s)?.waterfalls.get(&env.topic))
                    {
                        let next = run;
                        let snapshot = Arc::new(Waterfall::new());
                        for ((priority, _), handler) in chain {
                            let mw = if resilient {
                                isolate_interceptor(Arc::clone(&handler.handler))
                            } else {
                                Arc::clone(&handler.handler)
                            };
                            let _remove = snapshot.use_middleware(*priority, mw);
                        }
                        run = Arc::new(move |input| {
                            let next = Arc::clone(&next);
                            let snapshot = Arc::clone(&snapshot);
                            Box::pin(async move { snapshot.run(input, next).await })
                        });
                    }
                    Ok(run)
                });
                let count = usize::from(pipeline.is_ok());
                let result = match pipeline {
                    Ok(run) => run(env.clone()).await,
                    Err(err) => Err(err),
                };
                self.record_result(audit, &env, TopicKind::Intercept, count, &result);
                result
            })
            .await
    }

    pub fn has_interceptors(&self, topic: &str) -> bool {
        self.has_interceptors_in(&ScopePath::Global, topic)
    }

    pub fn has_interceptors_in(&self, scope: &ScopePath, topic: &str) -> bool {
        scope.validate().is_ok()
            && self.inner.read().is_ok_and(|g| {
                let g = self.execution_view(&g);
                scope.ancestors().iter().any(|layer| {
                    g.layers
                        .get(layer)
                        .is_some_and(|l| l.waterfalls.contains_key(topic))
                })
            })
    }
}
