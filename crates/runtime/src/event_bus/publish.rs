use std::panic::AssertUnwindSafe;

use futures::{future::join_all, FutureExt};

use super::*;

pub(super) type EmitSpawner = Box<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;

pub struct SubscriptionOptions {
    pub tenant_scope: String,
    pub priority: i32,
}

struct Publication {
    env: EventEnvelope,
    audit: AuditScope,
    targets: Vec<EventSubscriber>,
    host_targets: Vec<EventSubscriber>,
}

impl HostEventBus {
    pub fn subscribe(
        &self,
        owner_plugin: impl Into<String>,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        self.subscribe_in(
            &ScopePath::Global,
            owner_plugin,
            pattern,
            tenant_scope,
            handler,
            effects,
        );
    }

    pub fn subscribe_in(
        &self,
        scope: &ScopePath,
        owner_plugin: impl Into<String>,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        self.subscribe_ordered_in(
            scope,
            owner_plugin,
            pattern,
            SubscriptionOptions {
                tenant_scope: tenant_scope.into(),
                priority: 0,
            },
            handler,
            effects,
        );
    }

    pub fn subscribe_ordered_in(
        &self,
        scope: &ScopePath,
        owner: impl Into<String>,
        pattern: impl Into<String>,
        options: SubscriptionOptions,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        let SubscriptionOptions {
            tenant_scope,
            priority,
        } = options;
        if scope.validate().is_err()
            || scope
                .tenant_id()
                .is_some_and(|t| tenant_scope != "*" && t != tenant_scope)
        {
            return;
        }
        let entry = SubscriptionEntry {
            local_publisher: None,
            owner_plugin: owner.into(),
            pattern: pattern.into(),
            priority,
            tenant_scope,
            handler,
        };
        self.add_subscription(scope, entry, effects);
    }

    /// Unlike regular subscribers, client transports may only observe
    /// publications from the requested row in this exact kernel layer.
    pub fn subscribe_local_publisher(
        &self,
        scope: &ScopePath,
        publisher: String,
        tenant_scope: String,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        if scope.validate().is_err() || scope.tenant_id().is_some_and(|t| t != tenant_scope) {
            return;
        }
        self.add_subscription(
            scope,
            SubscriptionEntry {
                local_publisher: Some(publisher),
                owner_plugin: "host.client-sse".into(),
                pattern: "*".into(),
                priority: 0,
                tenant_scope,
                handler,
            },
            effects,
        );
    }

    /// Register a host-internal security/platform observer that receives matching events across
    /// all scopes without registering as a plugin/client subscriber in `active_subscribers_summary`.
    pub fn subscribe_host_hook(
        &self,
        pattern: impl Into<String>,
        handler: EventSubscriber,
        effects: &EffectStack,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let pattern = pattern.into();
        self.inner.edit(|g| {
            g.host_hooks.insert(id, (pattern.clone(), handler.clone()));
        });
        let inner = Arc::clone(&self.inner);
        effects.push_registration(move || {
            inner.edit(|g| {
                g.host_hooks.remove(&id);
            });
        });
    }

    fn add_subscription(&self, scope: &ScopePath, entry: SubscriptionEntry, effects: &EffectStack) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.inner.edit(|g| {
            g.layers
                .get_or_default(scope)
                .subscriptions
                .insert(id, entry.clone());
        });
        let inner = Arc::clone(&self.inner);
        let scope = scope.clone();
        effects.push_registration(move || {
            inner.edit(|g| {
                if let Some(layer) = g.layers.get_mut(&scope) {
                    layer.subscriptions.remove(&id);
                }
                g.prune(&scope);
            });
        });
    }

    fn publication(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        mode: DispatchMode,
    ) -> RuntimeResult<Publication> {
        let mut env = self.stamp_envelope(envelope);
        let mut audit = self.audit_scope();
        let mut host_targets = Vec::new();
        let targets = Self::lineage(scope, &env).and_then(|path| {
            let g = self.inner.read().map_err(bus_poisoned)?;
            let g = self.execution_view(&g);
            g.check_mode(&path, &env, mode)?;
            audit.private = g.protect(&path, &env, None);
            for (pattern, hook) in g.host_hooks.values() {
                if topic_matches(pattern, &env.topic) {
                    host_targets.push(Arc::clone(hook));
                }
            }
            let mut entries: Vec<_> = path
                .iter()
                .filter_map(|s| g.layers.get(s).map(|layer| (s, layer)))
                .flat_map(|(layer_scope, layer)| {
                    layer.subscriptions.iter().filter(move |(_, sub)| {
                        sub.local_publisher.is_none() || layer_scope == scope
                    })
                })
                .filter(|(_, sub)| {
                    if let Some(publisher) = &sub.local_publisher {
                        return publisher == &env.source_plugin
                            && sub.tenant_scope == env.tenant_id;
                    }
                    let tenant_ok = sub.tenant_scope == "*"
                        || env.tenant_id == "*"
                        || sub.tenant_scope == env.tenant_id;
                    tenant_ok && topic_matches(&sub.pattern, &env.topic)
                })
                .collect();
            entries.sort_unstable_by_key(|(id, sub)| (sub.priority, **id));
            Ok(entries
                .into_iter()
                .map(|(_, sub)| {
                    audit.private |= g.protect(&path, &env, Some(&sub.owner_plugin));
                    Arc::clone(&sub.handler)
                })
                .collect())
        });
        if targets.is_err() {
            self.record_result(audit, &env, TopicKind::Publish, 0, &targets);
        }
        env.metadata_only = audit.private;
        Ok(Publication {
            env,
            audit,
            targets: targets?,
            host_targets,
        })
    }

    /// Preserve serial, awaited dispatch for Schema 2.0 publishers.
    pub async fn publish(&self, envelope: EventEnvelope) -> usize {
        self.publish_in(&ScopePath::Global, envelope).await
    }

    pub async fn publish_in(&self, scope: &ScopePath, envelope: EventEnvelope) -> usize {
        self.publish_serial_in(scope, envelope).await.unwrap_or(0)
    }

    pub async fn dispatch_in(
        &self,
        scope: &ScopePath,
        env: EventEnvelope,
        mode: DispatchMode,
    ) -> RuntimeResult<usize> {
        match mode {
            DispatchMode::Emit => self.emit_in(scope, env),
            DispatchMode::Serial => self.publish_serial_in(scope, env).await,
            DispatchMode::Parallel => self.publish_parallel_in(scope, env).await,
            _ => Err(RuntimeError::Other(
                "dispatch mode requires a request or waterfall".into(),
            )),
        }
    }

    pub async fn publish_serial(&self, env: EventEnvelope) -> RuntimeResult<usize> {
        self.publish_serial_in(&ScopePath::Global, env).await
    }

    pub async fn publish_serial_in(
        &self,
        scope: &ScopePath,
        env: EventEnvelope,
    ) -> RuntimeResult<usize> {
        let binding = self.bind_tenant(scope, &env.tenant_id)?;
        let publication = binding.select(|| self.publication(scope, env, DispatchMode::Serial))?;
        binding.run(self.deliver(publication, false)).await
    }

    pub async fn publish_parallel(&self, env: EventEnvelope) -> RuntimeResult<usize> {
        self.publish_parallel_in(&ScopePath::Global, env).await
    }

    pub async fn publish_parallel_in(
        &self,
        scope: &ScopePath,
        env: EventEnvelope,
    ) -> RuntimeResult<usize> {
        let binding = self.bind_tenant(scope, &env.tenant_id)?;
        let publication =
            binding.select(|| self.publication(scope, env, DispatchMode::Parallel))?;
        binding.run(self.deliver(publication, true)).await
    }

    /// The embedding host supplies its executor. No timer or native runtime is required here.
    pub fn set_emit_spawner(&self, spawn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static) {
        let _ = self.emit_spawner.set(Box::new(spawn));
    }

    /// Dedicated background cleanup spawner for retired plugin teardown so `Retired::drop`
    /// never contends with bounded `emit_spawner` permits.
    pub fn set_cleanup_spawner(
        &self,
        spawn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static,
    ) {
        let _ = self.cleanup_spawner.set(Box::new(spawn));
    }

    pub fn emit(&self, env: EventEnvelope) -> RuntimeResult<usize> {
        self.emit_in(&ScopePath::Global, env)
    }

    pub fn emit_in(&self, scope: &ScopePath, env: EventEnvelope) -> RuntimeResult<usize> {
        let binding = self.bind_tenant(scope, &env.tenant_id)?;
        let publication = binding.select(|| self.publication(scope, env, DispatchMode::Emit))?;
        let count = publication.targets.len();
        let Some(spawn) = self.emit_spawner.get() else {
            let err = Err(RuntimeError::Other("event executor unavailable".into()));
            self.record_result(
                publication.audit,
                &publication.env,
                TopicKind::Publish,
                0,
                &err,
            );
            return err;
        };
        let bus = self.clone();
        spawn(Box::pin(async move {
            let _ = binding.run(bus.deliver(publication, true)).await;
        }));
        Ok(count)
    }

    async fn deliver(&self, publication: Publication, parallel: bool) -> RuntimeResult<usize> {
        let Publication {
            env,
            audit,
            targets,
            host_targets,
        } = publication;
        let count = targets.len();
        // Guard both synchronous callback creation and polling. Don't record panic payloads.
        let calls = targets.into_iter().map(|handler| {
            let event = env.clone();
            AssertUnwindSafe(async move { handler(event).await }).catch_unwind()
        });
        let mut failed = false;
        if parallel {
            failed = join_all(calls).await.iter().any(Result::is_err);
        } else {
            for call in calls {
                failed |= call.await.is_err();
            }
        }
        for hook in host_targets {
            let event = env.clone();
            let _ = AssertUnwindSafe(async move { hook(event).await })
                .catch_unwind()
                .await;
        }
        let result = if failed {
            Err(RuntimeError::Other("event subscriber failed".into()))
        } else {
            Ok(count)
        };
        self.record_result(audit, &env, TopicKind::Publish, count, &result);
        result
    }
}
