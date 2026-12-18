use super::*;

/// A handler declines with Ok(None), answers with Ok(Some(value)) or stops with an error.
pub type EventBailHandler =
    Arc<dyn Fn(EventEnvelope) -> BoxFuture<'static, RuntimeResult<Option<Value>>> + Send + Sync>;

#[derive(Clone)]
pub(super) struct BailEntry {
    pub(super) owner: String,
    handler: EventBailHandler,
}

impl HostEventBus {
    pub fn handle_bail_in(
        &self,
        scope: &ScopePath,
        owner: impl Into<String>,
        topic: impl Into<String>,
        priority: i32,
        handler: EventBailHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<()> {
        scope.validate().map_err(RuntimeError::Other)?;
        let key = (priority, self.next_id.fetch_add(1, Ordering::Relaxed));
        let topic = topic.into();
        let entry = BailEntry {
            owner: owner.into(),
            handler,
        };
        self.inner.edit(|g| {
            g.layers
                .get_or_default(scope)
                .bail
                .entry(topic.clone())
                .or_default()
                .insert(key, entry.clone());
        });
        let scope = scope.clone();
        let inner = Arc::clone(&self.inner);
        effects.push_registration(move || {
            inner.edit(|guard| {
                if let Some(layer) = guard.layers.get_mut(&scope) {
                    if let Some(entries) = layer.bail.get_mut(&topic) {
                        entries.remove(&key);
                        if entries.is_empty() {
                            layer.bail.remove(&topic);
                        }
                    }
                }
                guard.prune(&scope);
            });
        });
        Ok(())
    }

    pub async fn request_bail(&self, envelope: EventEnvelope) -> RuntimeResult<Option<Value>> {
        self.request_bail_in(&ScopePath::Global, envelope).await
    }

    /// Try the nearest layer in priority order. Declined requests fall back to outer layers.
    pub async fn request_bail_in(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
    ) -> RuntimeResult<Option<Value>> {
        let binding = self.bind_tenant(scope, &envelope.tenant_id)?;
        binding
            .run(async {
                let env = self.stamp_envelope(envelope);
                let mut audit = self.audit_scope();
                let mut delivered = 0;
                let result = async {
                    let path = Self::lineage(scope, &env)?;
                    let handlers: Vec<_> = {
                        let g = self.inner.read().map_err(bus_poisoned)?;
                        let g = self.execution_view(&g);
                        g.check_mode(&path, &env, DispatchMode::Bail)?;
                        audit.private = g.protect(&path, &env, None);
                        path.iter()
                            .filter_map(|s| g.layers.get(s)?.bail.get(&env.topic))
                            .flat_map(|entries| entries.values())
                            .map(|entry| {
                                audit.private |= g.protect(&path, &env, Some(&entry.owner));
                                Arc::clone(&entry.handler)
                            })
                            .collect()
                    };
                    for handler in handlers {
                        delivered += 1;
                        if let Some(value) = handler(env.clone()).await? {
                            return Ok(Some(value));
                        }
                    }
                    Ok(None)
                }
                .await;
                self.record_result(audit, &env, TopicKind::RequestReply, delivered, &result);
                result
            })
            .await
    }
}
