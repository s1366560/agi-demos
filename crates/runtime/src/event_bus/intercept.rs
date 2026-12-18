use super::*;
use std::sync::atomic::AtomicBool;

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
                            let _remove =
                                snapshot.use_middleware(*priority, Arc::clone(&handler.handler));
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
