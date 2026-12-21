use super::*;

impl EventBusInner {
    /// Only the nearest layer declaring this publisher's topic selects its mode.
    pub(super) fn check_mode(
        &self,
        path: &[ScopePath],
        env: &EventEnvelope,
        mode: DispatchMode,
    ) -> RuntimeResult<()> {
        for layer in path.iter().filter_map(|s| self.layers.get(s)) {
            let mut matched = false;
            for entry in layer.catalog.values().filter(|entry| {
                entry.kind == TopicKind::Publish
                    && entry.owner_plugin == env.source_plugin
                    && topic_matches(&entry.topic, &env.topic)
            }) {
                matched = true;
                if entry.mode.is_some_and(|declared| declared != mode) {
                    return Err(RuntimeError::Other("event dispatch mode mismatch".into()));
                }
            }
            if matched {
                break;
            }
        }
        Ok(())
    }

    /// Privacy is cumulative. A local override must not weaken a parent policy.
    /// Non-host catch-all policies must not redact host-owned plugin lifecycle
    /// broadcasts (`host.plugin.activated` / `host.plugin.deactivated`).
    pub(super) fn protect(
        &self,
        path: &[ScopePath],
        env: &EventEnvelope,
        recipient: Option<&str>,
    ) -> bool {
        let host_lifecycle = env.source_plugin == "host"
            && matches!(
                env.topic.as_str(),
                "host.plugin.activated" | "host.plugin.deactivated"
            );
        path.iter().filter_map(|s| self.layers.get(s)).any(|layer| {
            layer.policies.values().any(|(owner, patterns)| {
                if host_lifecycle && owner != "host" {
                    return false;
                }
                (owner == &env.source_plugin
                    || Some(owner.as_str()) == recipient
                    || layer
                        .catalog
                        .values()
                        .any(|e| &e.owner_plugin == owner && topic_matches(&e.topic, &env.topic)))
                    && patterns
                        .iter()
                        .any(|pattern| topic_matches(pattern, &env.topic))
            })
        })
    }
}

impl HostEventBus {
    pub fn register_metadata_only(&self, owner: &str, patterns: &[String], effects: &EffectStack) {
        self.register_metadata_only_in(&ScopePath::Global, owner, patterns, effects);
    }

    pub fn register_metadata_only_in(
        &self,
        scope: &ScopePath,
        owner: &str,
        patterns: &[String],
        effects: &EffectStack,
    ) {
        if !patterns.is_empty() {
            self.register_entry(scope, effects, |layer, id| {
                layer.policies.insert(id, (owner.into(), patterns.to_vec()));
            });
        }
    }

    pub fn register_catalog_entry(&self, entry: TopicCatalogEntry, effects: &EffectStack) {
        self.register_catalog_entry_in(&ScopePath::Global, entry, effects);
    }

    pub fn register_catalog_entry_in(
        &self,
        scope: &ScopePath,
        entry: TopicCatalogEntry,
        effects: &EffectStack,
    ) {
        self.register_entry(scope, effects, |layer, id| {
            layer.catalog.retain(|_, e| {
                !(e.owner_plugin == entry.owner_plugin
                    && e.topic == entry.topic
                    && e.kind == entry.kind)
            });
            layer.catalog.insert(id, entry.clone());
        });
    }

    fn register_entry(
        &self,
        scope: &ScopePath,
        effects: &EffectStack,
        register: impl Fn(&mut EventLayer, u64),
    ) {
        if scope.validate().is_err() {
            return;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.inner.edit(|guard| {
            register(guard.layers.get_or_default(scope), id);
        });
        let scope = scope.clone();
        let inner = Arc::clone(&self.inner);
        effects.push_registration(move || {
            inner.edit(|guard| {
                if let Some(layer) = guard.layers.get_mut(&scope) {
                    layer.catalog.remove(&id);
                    layer.policies.remove(&id);
                }
                guard.prune(&scope);
            });
        });
    }

    /// Unscoped diagnostics may only expose global catalog entries.
    pub fn catalog(&self) -> Vec<TopicCatalogEntry> {
        self.inner
            .read()
            .map(|guard| {
                self.execution_view(&guard)
                    .layers
                    .get(&ScopePath::Global)
                    .into_iter()
                    .flat_map(|layer| layer.catalog.values().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns `true` when `env` was stamped metadata-only at publish time or
    /// any active `metadata_only_topics` policy protects `env`.
    /// Fails closed (`true`) if the event scope is invalid or the bus lock is poisoned.
    pub fn is_metadata_only(&self, env: &EventEnvelope) -> bool {
        if env.metadata_only {
            return true;
        }
        let Ok(path) = Self::lineage(&ScopePath::Global, env) else {
            return true;
        };
        let Ok(guard) = self.inner.read() else {
            return true;
        };
        self.execution_view(&guard).protect(&path, env, None)
    }
}
