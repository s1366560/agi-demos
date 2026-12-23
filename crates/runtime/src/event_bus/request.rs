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
    binding: Option<ExecutionBinding>,
    bus: HostEventBus,
    principal: PrincipalContext,
    scope: ScopePath,
    layers: Vec<BTreeMap<String, (String, Registration)>>,
}

impl RequestSnapshot {
    /// Resolve an exact declared handler, respecting the original scope and
    /// registration. A shadowing wildcard or an unscoped host callback cannot
    /// assert a plugin capability, even with a matching owner string.
    pub fn provider_for(&self, topic: &str, capability: &str) -> Option<String> {
        self.provider_at(topic, capability).map(|(id, _)| id)
    }

    /// A response subscription must also pin the layer that owns the command.
    pub fn provider_at(&self, topic: &str, capability: &str) -> Option<(String, ScopePath)> {
        self.authorized_provider(topic, capability, None, None)
    }

    /// Activation IDs belong to the provider's registry. Pin the registration
    /// from that same layer so a same-named callback cannot take its place.
    pub(crate) fn provider_registration(
        &self,
        scope: &ScopePath,
        topic: &str,
        dependency: &crate::manifest::PluginDependencySpec,
    ) -> Option<(String, Registration)> {
        let (owner, layer) = self.authorized_provider(
            topic,
            &dependency.target,
            None,
            dependency.version_range.as_deref(),
        )?;
        if &layer != scope {
            return None;
        }
        let (_, registration) = self
            .layers
            .iter()
            .find_map(|layer| resolve_topic(layer, topic))?;
        Some((owner, registration.clone()))
    }

    /// Recheck the same provider's authority to make an additional request
    /// (for example a private reply) inside the original execution.
    pub fn provider_for_callback(
        &self,
        topic: &str,
        capability: &str,
        callback: &str,
    ) -> Option<String> {
        self.authorized_provider(topic, capability, Some(callback), None)
            .map(|(id, _)| id)
    }

    /// The dispatcher, not the caller, stamps the scope. A same-named row
    /// in another layer must not be able to use a leaked reply address.
    pub fn accepts_callback(&self, topic: &str, capability: &str, env: &EventEnvelope) -> bool {
        env.tenant_id == self.principal.tenant_id
            && env.user_id == self.principal.user_id
            && env.caller_role == self.principal.role
            && env.caller_superadmin == self.principal.is_platform_superadmin()
            && self
                .authorized_provider(topic, capability, Some(&env.topic), None)
                .is_some_and(|(owner, scope)| {
                    owner == env.source_plugin && env.request_scope.as_ref() == Some(&scope)
                })
    }

    fn authorized_provider(
        &self,
        topic: &str,
        capability: &str,
        callback: Option<&str>,
        version_range: Option<&str>,
    ) -> Option<(String, ScopePath)> {
        let layer = self
            .layers
            .iter()
            .find(|layer| resolve_topic(layer, topic).is_some())?;
        let (_, expected) = layer.get(topic)?;
        self.binding().ok()?.select(|| {
            let authority = {
                let guard = self.bus.inner.read().ok()?;
                let view = self.bus.execution_view(&guard);
                let handler = view.resolve_handler(&self.scope.ancestors(), topic)?;
                if &handler.id != expected {
                    return None;
                }
                handler.authority.upgrade()?
            };
            let manifest = authority.manifest();
            if !manifest.provides.iter().any(|item| item == capability)
                || version_range.is_some_and(|range| {
                    !range.trim().is_empty()
                        && !crate::dependency_version_satisfies(&manifest.version, range)
                })
                || !manifest
                    .events
                    .handles
                    .iter()
                    .any(|item| item.topic == topic)
            {
                return None;
            }
            let tenant = &self.principal.tenant_id;
            authority
                .require_capability(tenant, &format!("event:handle:{topic}"))
                .ok()?;
            if let Some(reply) = callback {
                authority
                    .require_capability(tenant, &format!("event:request:{reply}"))
                    .ok()?;
            }
            Some((authority.plugin_id().to_owned(), authority.scope().clone()))
        })
    }

    /// Verify that the exact resolved handler for `topic` belongs to an active
    /// `ScopedHostApi` fiber for `expected_owner` and that `expected_owner` holds
    /// both `event:handle:{topic}` and host-granted `capability` for this
    /// snapshot's tenant. Fails closed (`false`) for wildcard handlers, unscoped
    /// host callbacks (`HostEventBus::handle`), spoofed owners, retired/candidate
    /// fibers, or missing capability grants.
    pub fn provider_holds_capability(
        &self,
        topic: &str,
        expected_owner: &str,
        capability: &str,
    ) -> bool {
        let Some(layer) = self
            .layers
            .iter()
            .find(|layer| resolve_topic(layer, topic).is_some())
        else {
            return false;
        };
        let Some((owner, expected)) = layer.get(topic) else {
            return false;
        };
        if owner != expected_owner {
            return false;
        }
        let Ok(binding) = self.binding() else {
            return false;
        };
        let tenant = &self.principal.tenant_id;
        binding
            .select(|| {
                let authority = {
                    let guard = self.bus.inner.read().ok()?;
                    let view = self.bus.execution_view(&guard);
                    let handler = view.resolve_handler(&self.scope.ancestors(), topic)?;
                    if &handler.id != expected || handler.owner_plugin != expected_owner {
                        return None;
                    }
                    handler.authority.upgrade()?
                };
                if authority.plugin_id() != expected_owner {
                    return None;
                }
                authority
                    .require_capability(tenant, &format!("event:handle:{topic}"))
                    .ok()?;
                authority.require_capability(tenant, capability).ok()?;
                Some(true)
            })
            .unwrap_or(false)
    }

    pub fn binding(&self) -> RuntimeResult<&ExecutionBinding> {
        self.binding
            .as_ref()
            .ok_or_else(|| RuntimeError::Other("invalid discovery scope".into()))
    }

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
        let binding = self.binding()?;
        let journal_principal = match source {
            Some(j) => binding
                .select(|| j.tool_principal(&env, &self.scope, &self.bus))?
                .map(Arc::new),
            None => None,
        };
        if let ScopePath::Session { session_id, .. } = &self.scope {
            if self.principal.auth_method == "session_tool"
                && env
                    .payload
                    .get("session_id")
                    .is_some_and(|id| id.as_str() != Some(session_id.as_str()))
            {
                return Err(RuntimeError::Other(
                    "event session does not match discovery".into(),
                ));
            }
        }
        let registration = self
            .layers
            .iter()
            .find_map(|layer| resolve_topic(layer, &env.topic))
            .filter(|(provider, _)| {
                provider == owner
                    && env.tenant_id == self.principal.tenant_id
                    && env.user_id == self.principal.user_id
                    && env.caller_role == self.principal.role
                    && env.caller_auth_method == self.principal.auth_method
                    && env.caller_superadmin == self.principal.is_platform_superadmin()
            })
            .ok_or_else(|| {
                RuntimeError::Other(format!(
                    "no matching provider at discovery for '{}'",
                    env.topic
                ))
            })?;
        // The receipt belongs to this invocation in the original execution binding.
        let identity = Arc::new(());
        match binding
            .run(self.bus.dispatch_request(
                &self.scope,
                env,
                None,
                Some(registration.1.clone()),
                Some(ToolRequest {
                    identity: identity.clone(),
                    native_service: false,
                    journal_principal,
                }),
            ))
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
/// Ordinary replacement invalidates the registration. A parallel replacement
/// may keep it reachable inside its original execution only.
#[derive(Clone)]
pub struct BoundRequest {
    binding: ExecutionBinding,
    bus: HostEventBus,
    principal: PrincipalContext,
    topic: String,
    registration: Registration,
}

impl BoundRequest {
    pub fn is_current(&self) -> bool {
        self.binding.select(|| {
            self.bus.exact_registration(&self.topic, &self.principal)
                == Some(self.registration.clone())
        })
    }

    pub async fn request(&self, source: &str, payload: Value) -> RuntimeResult<Value> {
        let env = EventEnvelope::new(&self.topic, source, &self.principal, payload);
        let reply = self
            .binding
            .run(
                self.bus
                    .request_bound(&ScopePath::Global, env, self.registration.clone()),
            )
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
        let mismatched = matches!(scope, ScopePath::Session {session_id,..} if principal.auth_method == "session_tool"
            && (principal.user_id != format!("session:{session_id}") || principal.role != "member" || !principal.permissions.is_empty()));
        let binding = if mismatched {
            None
        } else {
            self.bind_execution(scope, principal).ok()
        };
        let mut layers = Vec::new();
        if let Some(lease) = &binding {
            lease.select(|| {
                let Ok(guard) = self.inner.read() else { return };
                let guard = self.execution_view(&guard);
                for layer in scope.ancestors().iter().filter_map(|s| guard.layers.get(s)) {
                    layers.push(
                        layer
                            .handlers
                            .iter()
                            .map(|(topic, entry)| {
                                (
                                    topic.clone(),
                                    (entry.owner_plugin.clone(), entry.id.clone()),
                                )
                            })
                            .collect(),
                    );
                }
            });
        }
        RequestSnapshot {
            binding,
            bus: self.clone(),
            principal: principal.clone(),
            scope: scope.clone(),
            layers,
        }
    }

    fn exact_registration(
        &self,
        topic: &str,
        principal: &PrincipalContext,
    ) -> Option<Registration> {
        let scope = ScopePath::for_tenant(&principal.tenant_id);
        scope.validate().ok()?;
        let guard = self.inner.read().ok()?;
        let guard = self.execution_view(&guard);
        for layer in scope.ancestors().iter().filter_map(|s| guard.layers.get(s)) {
            if layer.handler(topic).is_some() {
                // A wildcard shadows its parent but cannot claim a named capability.
                return layer.handlers.get(topic).map(|entry| entry.id.clone());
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
        let binding = self.bind_execution(&ScopePath::Global, principal).ok()?;
        let registration = binding.select(|| self.exact_registration(topic, principal))?;
        Some(BoundRequest {
            binding,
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
        self.register_handler(
            scope,
            topic.into(),
            HandlerEntry {
                id: Registration::default(),
                owner_plugin: owner_plugin.into(),
                authority: std::sync::Weak::new(),
                handler,
            },
            effects,
        )
    }

    pub(crate) fn handle_scoped(
        &self,
        owner: &Arc<crate::ScopedHostApi>,
        topic: String,
        handler: EventRequestHandler,
    ) -> RuntimeResult<()> {
        self.register_handler(
            owner.scope(),
            topic,
            HandlerEntry {
                id: Registration::default(),
                owner_plugin: owner.plugin_id().to_owned(),
                authority: Arc::downgrade(owner),
                handler,
            },
            owner.effects(),
        )
    }

    fn register_handler(
        &self,
        scope: &ScopePath,
        topic: String,
        entry: HandlerEntry,
        effects: &EffectStack,
    ) -> RuntimeResult<()> {
        scope.validate().map_err(RuntimeError::Other)?;
        let id = entry.id.clone();
        {
            let mut guard = self.inner.write().map_err(bus_poisoned)?;
            let layer = guard.layers.get_or_default(scope);
            if let Some(existing) = layer.handlers.get(&topic) {
                return Err(RuntimeError::Other(format!(
                    "event topic '{}' is already handled by plugin '{}'",
                    topic, existing.owner_plugin
                )));
            }
            layer.handlers.insert(topic.clone(), entry);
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
    ) -> RuntimeResult<(Registration, Registration)> {
        let path = Self::lineage(scope, request)?;
        let guard = self.inner.read().map_err(bus_poisoned)?;
        let guard = self.execution_view(&guard);
        for layer in path.iter().filter_map(|s| guard.layers.get(s)) {
            match (layer.handler(&request.topic), layer.handler(cleanup_topic)) {
                (None, None) => continue,
                (Some(open), Some(close)) if open.owner_plugin == close.owner_plugin => {
                    return Ok((open.id.clone(), close.id.clone()));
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
        registration: Registration,
    ) -> RuntimeResult<Value> {
        self.dispatch_request(scope, envelope, None, Some(registration), None)
            .await
    }

    async fn dispatch_request(
        &self,
        scope: &ScopePath,
        envelope: EventEnvelope,
        expected_owner: Option<&str>,
        registration: Option<Registration>,
        tool_request: Option<ToolRequest>,
    ) -> RuntimeResult<Value> {
        let binding =
            self.bind_origin(scope, &envelope.tenant_id, envelope.caller_superadmin, None)?;
        binding
            .run(async {
                let mut env = self.stamp_envelope(envelope);
                env.request_scope = Some(scope.clone());
                // Never inherit a previous tool's receipt through a forwarded envelope.
                env.tool_request = tool_request;
                let mut audit = self.audit_scope();
                let handler = Self::lineage(scope, &env).and_then(|path| {
                    let g = self.inner.read().map_err(bus_poisoned)?;
                    let g = self.execution_view(&g);
                    audit.private = g.protect(&path, &env, expected_owner);
                    // Resolve once, then pin under the same lock. A mismatched nearest owner
                    // must never receive the data or trigger a walk to another provider.
                    let callback = binding.callback(&env.topic);
                    audit.private |= callback.is_some();
                    callback
                        .as_ref()
                        .or_else(|| g.resolve_handler(&path, &env.topic))
                        .filter(|entry| {
                            expected_owner.is_none_or(|owner| entry.owner_plugin == owner)
                        })
                        .filter(|entry| registration.as_ref().is_none_or(|id| &entry.id == id))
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
            })
            .await
    }

    pub fn handler_owner(&self, scope: &ScopePath, topic: &str) -> Option<String> {
        scope.validate().ok()?;
        let g = self.inner.read().ok()?;
        self.execution_view(&g)
            .resolve_handler(&scope.ancestors(), topic)
            .map(|entry| entry.owner_plugin.clone())
    }

    pub fn has_handler(&self, topic: &str) -> bool {
        self.has_handler_in(&ScopePath::Global, topic)
    }

    pub fn has_handler_in(&self, scope: &ScopePath, topic: &str) -> bool {
        scope.validate().is_ok()
            && self.inner.read().is_ok_and(|g| {
                self.execution_view(&g)
                    .resolve_handler(&scope.ancestors(), topic)
                    .is_some()
            })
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
        let g = self.execution_view(&g);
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
