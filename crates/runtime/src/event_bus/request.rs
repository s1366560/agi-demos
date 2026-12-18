use super::*;

#[derive(Clone, PartialEq)]
pub(super) struct ToolRequest {
    identity: Arc<()>,
    native_service: bool,
    // Native, non-serializable proof only. Forwarded envelopes lose this field.
    journal_principal: Option<Arc<PrincipalContext>>,
}

impl std::fmt::Debug for ToolRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRequest").finish_non_exhaustive()
    }
}

/// Native-only evidence. The guest ABI carries neither this type nor a flag
/// that a tool could populate in its JSON response.
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct ToolRejection {
    identity: Arc<()>,
    reason: String,
}

impl EventEnvelope {
    pub(crate) fn journal_principal(&self) -> Option<PrincipalContext> {
        self.tool_request
            .as_ref()
            .and_then(|r| r.journal_principal.as_deref())
            .cloned()
            .or_else(|| (self.caller_auth_method != "session_tool").then(|| self.to_principal()))
    }

    pub(crate) fn bind_native_service(&mut self, bound: bool) {
        if let Some(request) = self.tool_request.as_mut() {
            request.native_service = bound;
        }
    }

    /// Reject this invocation only when no external mutation could have occurred.
    /// Ordinary and nested handlers retain the default unknown-effect behavior.
    pub fn reject_tool(&self, reason: impl Into<String>) -> RuntimeError {
        let Some(request) = self.tool_request.as_ref().filter(|r| r.native_service) else {
            return RuntimeError::Other(reason.into());
        };
        RuntimeError::ToolRejected(ToolRejection {
            identity: request.identity.clone(),
            reason: reason.into(),
        })
    }
}

fn resolve_topic<'a, T>(handlers: &'a BTreeMap<String, T>, topic: &str) -> Option<&'a T> {
    handlers.get(topic).or_else(|| {
        handlers
            .iter()
            .find(|(pattern, _)| pattern.ends_with('*') && topic_matches(pattern, topic))
            .map(|(_, entry)| entry)
    })
}

impl EventLayer {
    fn handler(&self, topic: &str) -> Option<&HandlerEntry> {
        resolve_topic(&self.handlers, topic)
    }
}

/// Capture only registration identities before asynchronous tool discovery.
/// Keeping handlers here would retain plugin instances after unload.
pub struct RequestSnapshot {
    bus: HostEventBus,
    tenant_id: String,
    scope: ScopePath,
    layers: Vec<BTreeMap<String, (String, u64)>>,
}

impl RequestSnapshot {
    pub async fn request_to(&self, owner: &str, env: EventEnvelope) -> RuntimeResult<Value> {
        self.request_to_with_journal(owner, env, None).await
    }

    /// An authenticated operation can lend its identity to a provider's
    /// journal binding. This does not elevate the tool event or its payload.
    pub async fn request_to_with_journal(
        &self,
        owner: &str,
        env: EventEnvelope,
        source: Option<&crate::journal::ScopedJournal>,
    ) -> RuntimeResult<Value> {
        let journal_principal = source
            .map(|j| j.tool_principal(&env, &self.scope, &self.bus))
            .transpose()?
            .map(Arc::new);
        let registration = self
            .layers
            .iter()
            .find_map(|layer| resolve_topic(layer, &env.topic))
            .filter(|(provider, _)| provider == owner && env.tenant_id == self.tenant_id)
            .ok_or_else(|| {
                RuntimeError::Other(format!(
                    "no matching provider at discovery for '{}'",
                    env.topic
                ))
            })?;
        // One opaque receipt per invocation. A handler cannot relay another
        // tool's rejection to certify its own effects, even across buses.
        let identity = Arc::new(());
        match self
            .bus
            .dispatch_request(
                &self.scope,
                env,
                None,
                Some(registration.1),
                Some(ToolRequest {
                    identity: identity.clone(),
                    native_service: false,
                    journal_principal,
                }),
            )
            .await
        {
            Err(RuntimeError::ToolRejected(rejection))
                if !Arc::ptr_eq(&rejection.identity, &identity) =>
            {
                Err(RuntimeError::Other(rejection.reason))
            }
            result => result,
        }
    }
}

impl EventBusInner {
    fn remove_handler(
        &mut self,
        scope: &ScopePath,
        topic: &str,
        matches: impl FnOnce(&HandlerEntry) -> bool,
    ) -> bool {
        let Some(layer) = self.layers.get_mut(scope) else {
            return false;
        };
        if !layer.handlers.get(topic).is_some_and(matches) {
            return false;
        }
        layer.handlers.remove(topic);
        self.prune(scope);
        true
    }

    fn resolve_handler(&self, path: &[ScopePath], topic: &str) -> Option<&HandlerEntry> {
        path.iter()
            .find_map(|scope| self.layers.get(scope)?.handler(topic))
    }
}

/// A caller-specific handle to the exact registration resolved at discovery.
/// Never retain a handler itself: a retired generation must stay unreachable.
#[derive(Clone)]
pub struct BoundRequest {
    bus: HostEventBus,
    principal: PrincipalContext,
    topic: String,
    registration: u64,
}

impl BoundRequest {
    pub fn is_current(&self) -> bool {
        self.bus.exact_registration(&self.topic, &self.principal) == Some(self.registration)
    }

    pub async fn request(&self, source: &str, payload: Value) -> RuntimeResult<Value> {
        let env = EventEnvelope::new(&self.topic, source, &self.principal, payload);
        let reply = self
            .bus
            .request_bound(&ScopePath::Global, env, self.registration)
            .await?;
        if !self.is_current() {
            return Err(RuntimeError::Other(
                "event provider changed during request".into(),
            ));
        }
        Ok(reply)
    }
}

impl HostEventBus {
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Preserve tenant shadowing and wildcard precedence across discovery and dispatch.
    pub fn request_snapshot(&self, principal: &PrincipalContext) -> RequestSnapshot {
        self.request_snapshot_in(&ScopePath::for_tenant(&principal.tenant_id), principal)
    }

    /// Preserve full scope-stack shadowing (Global -> Tenant -> Workspace -> Session)
    /// across discovery and dispatch.
    pub fn request_snapshot_in(
        &self,
        scope: &ScopePath,
        principal: &PrincipalContext,
    ) -> RequestSnapshot {
        let mut layers = Vec::new();
        if let (Ok(()), Ok(guard)) = (scope.validate(), self.inner.read()) {
            for layer in scope.ancestors().iter().filter_map(|s| guard.layers.get(s)) {
                layers.push(
                    layer
                        .handlers
                        .iter()
                        .map(|(topic, entry)| {
                            (topic.clone(), (entry.owner_plugin.clone(), entry.id))
                        })
                        .collect(),
                );
            }
        }
        RequestSnapshot {
            bus: self.clone(),
            tenant_id: principal.tenant_id.clone(),
            scope: scope.clone(),
            layers,
        }
    }

    fn exact_registration(&self, topic: &str, principal: &PrincipalContext) -> Option<u64> {
        let scope = ScopePath::for_tenant(&principal.tenant_id);
        scope.validate().ok()?;
        let guard = self.inner.read().ok()?;
        for layer in scope.ancestors().iter().filter_map(|s| guard.layers.get(s)) {
            if layer.handler(topic).is_some() {
                // A wildcard shadows its parent but cannot claim a named capability.
                return layer.handlers.get(topic).map(|entry| entry.id);
            }
        }
        None
    }

    /// Use the same authenticated tenant lineage as request(), including shadowing.
    pub fn bind_exact_request(
        &self,
        topic: &str,
        principal: &PrincipalContext,
    ) -> Option<BoundRequest> {
        let registration = self.exact_registration(topic, principal)?;
        Some(BoundRequest {
            bus: self.clone(),
            principal: principal.clone(),
            topic: topic.into(),
            registration,
        })
    }

    pub fn handle(
        &self,
        owner_plugin: impl Into<String>,
        topic: impl Into<String>,
        handler: EventRequestHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<()> {
        self.handle_in(&ScopePath::Global, owner_plugin, topic, handler, effects)
    }

    /// Only one owner may handle a topic in each layer. A child layer can shadow its parent.
    pub fn handle_in(
        &self,
        scope: &ScopePath,
        owner_plugin: impl Into<String>,
        topic: impl Into<String>,
        handler: EventRequestHandler,
        effects: &EffectStack,
    ) -> RuntimeResult<()> {
        scope.validate().map_err(RuntimeError::Other)?;
        let owner_plugin = owner_plugin.into();
        let topic = topic.into();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut guard = self.inner.write().map_err(bus_poisoned)?;
            let layer = guard.layers.get_or_default(scope);
            if let Some(existing) = layer.handlers.get(&topic) {
                return Err(RuntimeError::Other(format!(
                    "event topic '{}' is already handled by plugin '{}'",
                    topic, existing.owner_plugin
                )));
            }
            layer.handlers.insert(
                topic.clone(),
                HandlerEntry {
                    id,
                    owner_plugin,
                    handler,
                },
            );
        }
        let inner = Arc::clone(&self.inner);
        let scope = scope.clone();
        effects.push_registration(move || {
            inner.edit(|guard| {
                // Explicit unregister + re-register can reuse the owner and topic.
                guard.remove_handler(&scope, &topic, |entry| entry.id == id);
            });
        });
        Ok(())
    }

    pub fn unregister_handler(&self, owner_plugin: &str, topic: &str) -> bool {
        self.unregister_handler_in(&ScopePath::Global, owner_plugin, topic)
    }

    pub fn unregister_handler_in(
        &self,
        scope: &ScopePath,
        owner_plugin: &str,
        topic: &str,
    ) -> bool {
        self.inner.write().is_ok_and(|mut g| {
            g.remove_handler(scope, topic, |entry| entry.owner_plugin == owner_plugin)
        })
    }

    pub async fn request(&self, envelope: EventEnvelope) -> RuntimeResult<Value> {
        self.request_in(&ScopePath::Global, envelope).await
    }

    pub async fn request_in(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
    ) -> RuntimeResult<Value> {
        self.dispatch_request(scope, envelope, None, None, None)
            .await
    }

    pub async fn request_to(
        &self,
        expected_owner: &str,
        envelope: EventEnvelope,
    ) -> RuntimeResult<Value> {
        self.request_to_in(&ScopePath::Global, expected_owner, envelope)
            .await
    }

    pub async fn request_to_in(
        &self,
        scope: &ScopePath,
        expected_owner: &str,
        envelope: EventEnvelope,
    ) -> RuntimeResult<Value> {
        self.dispatch_request(scope, envelope, Some(expected_owner), None, None)
            .await
    }

    /// Both ends of a resource lifecycle must resolve to the same provider
    /// in the same layer. Pin registrations, since plugin IDs can be reused.
    pub(crate) fn request_pair_ids(
        &self,
        scope: &ScopePath,
        request: &EventEnvelope,
        cleanup_topic: &str,
    ) -> RuntimeResult<(u64, u64)> {
        let path = Self::lineage(scope, request)?;
        let guard = self.inner.read().map_err(bus_poisoned)?;
        for layer in path.iter().filter_map(|s| guard.layers.get(s)) {
            match (layer.handler(&request.topic), layer.handler(cleanup_topic)) {
                (None, None) => continue,
                (Some(open), Some(close)) if open.owner_plugin == close.owner_plugin => {
                    return Ok((open.id, close.id));
                }
                _ => break,
            }
        }
        Err(RuntimeError::Other(format!(
            "no common provider for '{}' and '{cleanup_topic}'",
            request.topic
        )))
    }

    pub(crate) async fn request_bound(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        registration: u64,
    ) -> RuntimeResult<Value> {
        self.dispatch_request(scope, envelope, None, Some(registration), None)
            .await
    }

    async fn dispatch_request(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        expected_owner: Option<&str>,
        registration: Option<u64>,
        tool_request: Option<ToolRequest>,
    ) -> RuntimeResult<Value> {
        let mut env = self.stamp_envelope(envelope);
        env.request_scope = Some(scope.clone());
        // Never inherit an outer invocation's receipt through a forwarded envelope.
        env.tool_request = tool_request;
        let mut audit = self.audit_scope();
        let handler = Self::lineage(scope, &env).and_then(|path| {
            let g = self.inner.read().map_err(bus_poisoned)?;
            audit.private = g.protect(&path, &env, expected_owner);
            // Resolve once, then pin under the same lock. A mismatched nearest owner
            // must never receive the data or trigger a walk to another provider.
            g.resolve_handler(&path, &env.topic)
                .filter(|entry| expected_owner.is_none_or(|owner| entry.owner_plugin == owner))
                .filter(|entry| registration.is_none_or(|id| entry.id == id))
                .map(|entry| {
                    audit.private |= g.protect(&path, &env, Some(&entry.owner_plugin));
                    Arc::clone(&entry.handler)
                })
                .ok_or_else(|| {
                    // A retired provider's privacy policy may have gone away.
                    audit.private |= registration.is_some();
                    RuntimeError::Other(format!(
                        "no active plugin handles event topic '{}'",
                        env.topic
                    ))
                })
        });
        let count = usize::from(handler.is_ok());
        let result = match handler {
            Ok(handler) => handler(env.clone()).await,
            Err(err) => Err(err),
        };
        self.record_result(audit, &env, TopicKind::RequestReply, count, &result);
        result
    }

    pub fn has_handler(&self, topic: &str) -> bool {
        self.has_handler_in(&ScopePath::Global, topic)
    }

    pub fn has_handler_in(&self, scope: &ScopePath, topic: &str) -> bool {
        scope.validate().is_ok()
            && self
                .inner
                .read()
                .is_ok_and(|g| g.resolve_handler(&scope.ancestors(), topic).is_some())
    }

    pub fn handled_topics(&self) -> Vec<(String, String)> {
        self.handled_topics_in(&ScopePath::Global)
    }

    pub fn handled_topics_in(&self, scope: &ScopePath) -> Vec<(String, String)> {
        let Ok(g) = self.inner.read() else {
            return Vec::new();
        };
        if scope.validate().is_err() {
            return Vec::new();
        }
        let path = scope.ancestors();
        let mut visible = BTreeMap::new();
        for layer in path.iter().filter_map(|s| g.layers.get(s)) {
            for topic in layer.handlers.keys() {
                if let Some(entry) = g.resolve_handler(&path, topic) {
                    visible.insert(topic.clone(), entry.owner_plugin.clone());
                }
            }
        }
        visible.into_iter().collect()
    }
}

#[cfg(test)]
mod tool_tests {
    use super::*;

    #[test]
    fn journal_identity_cannot_be_forwarded_or_serialized() {
        let mut actor = PrincipalContext::anonymous("t");
        actor.user_id = "original-actor".into();
        let mut tool = PrincipalContext::anonymous("t");
        tool.auth_method = "session_tool".into();
        tool.user_id = "session:a".into();
        let mut env = EventEnvelope::new(
            "tools.invoke.run",
            "runner",
            &tool,
            serde_json::json!({"session_id":"a"}),
        );
        env.tool_request = Some(ToolRequest {
            identity: Arc::new(()),
            native_service: true,
            journal_principal: Some(Arc::new(actor.clone())),
        });
        assert_eq!(env.journal_principal(), Some(actor));
        assert!(!format!("{env:?}").contains("original-actor"));
        let wire = serde_json::to_string(&env).unwrap();
        assert!(!wire.contains("original-actor"));
        let guest: EventEnvelope = serde_json::from_str(&wire).unwrap();
        assert_eq!(guest.journal_principal(), None);
        let forwarded = HostEventBus::new().stamp_envelope(env);
        assert_eq!(forwarded.journal_principal(), None);
        assert!(!matches!(
            forwarded.reject_tool("no"),
            RuntimeError::ToolRejected(_)
        ));
    }
}
