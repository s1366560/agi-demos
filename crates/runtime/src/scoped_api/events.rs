//! Event operations use the mount's scope, never the caller's payload.
use super::*;
use crate::event_bus::{EventBailHandler, SubscriptionOptions};
use crate::{topic_matches, DispatchMode, PLUGIN_SCHEMA_VERSION_V2};

impl ScopedHostApi {
    fn publisher(
        &self,
        principal: &PrincipalContext,
        topic: String,
        payload: Value,
    ) -> RuntimeResult<EventEnvelope> {
        self.require_capability(&principal.tenant_id, &format!("event:publish:{topic}"))?;
        Ok(EventEnvelope::new(
            topic,
            self.plugin_id.clone(),
            principal,
            payload,
        ))
    }

    pub async fn events_publish(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<usize> {
        let env = self.publisher(principal, topic.into(), payload)?;
        let mode = self
            .manifest
            .events
            .publishes
            .iter()
            .find(|entry| topic_matches(&entry.topic, &env.topic))
            .and_then(|entry| self.manifest.publish_mode(&entry.topic))
            .unwrap_or(DispatchMode::Serial);
        self.kernel
            .events()
            .dispatch_in(self.scope(), env, mode)
            .await
    }

    pub fn events_emit(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<usize> {
        let env = self.publisher(principal, topic.into(), payload)?;
        self.kernel.events().emit_in(self.scope(), env)
    }

    pub async fn events_parallel(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<usize> {
        let env = self.publisher(principal, topic.into(), payload)?;
        self.kernel
            .events()
            .publish_parallel_in(self.scope(), env)
            .await
    }

    pub async fn events_serial(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<usize> {
        let env = self.publisher(principal, topic.into(), payload)?;
        self.kernel
            .events()
            .publish_serial_in(self.scope(), env)
            .await
    }

    pub fn events_subscribe(
        &self,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        handler: EventSubscriber,
    ) -> RuntimeResult<()> {
        self.events_subscribe_ordered(pattern, tenant_scope, 0, handler)
    }

    pub fn events_subscribe_ordered(
        &self,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        priority: i32,
        handler: EventSubscriber,
    ) -> RuntimeResult<()> {
        let pattern = pattern.into();
        let mut tenant_scope = tenant_scope.into();
        if tenant_scope == "*" {
            tenant_scope = self.mount_tenant().into();
        }
        let cap = format!("event:subscribe:{pattern}");
        self.require_capability(&tenant_scope, &cap)?;
        let api = self.clone();
        self.kernel.events().subscribe_ordered_in(
            self.scope(),
            self.plugin_id.clone(),
            pattern,
            SubscriptionOptions {
                tenant_scope,
                priority,
            },
            Arc::new(move |env| {
                let (api, cap, handler) = (api.clone(), cap.clone(), handler.clone());
                Box::pin(async move {
                    if api
                        .check_operation(&env.to_principal(), &cap)
                        .await
                        .is_err()
                    {
                        return;
                    }
                    handler(env).await
                })
            }),
            &self.effects,
        );
        Ok(())
    }

    pub fn events_handle(
        &self,
        topic: impl Into<String>,
        handler: EventRequestHandler,
    ) -> RuntimeResult<()> {
        let topic = topic.into();
        let cap = format!("event:handle:{topic}");
        self.require_capability(self.mount_tenant(), &cap)?;
        let api = self.clone();
        self.kernel.events().handle_in(
            self.scope(),
            self.plugin_id.clone(),
            topic,
            Arc::new(move |mut env| {
                let (api, cap, handler) = (api.clone(), cap.clone(), handler.clone());
                Box::pin(async move {
                    api.check_operation(&env.to_principal(), &cap).await?;
                    env.bind_native_service(api.service.is_some());
                    handler(env).await
                })
            }),
            &self.effects,
        )
    }

    pub fn events_handle_bail(
        &self,
        topic: impl Into<String>,
        priority: i32,
        handler: EventBailHandler,
    ) -> RuntimeResult<()> {
        let topic = topic.into();
        let cap = format!("event:handle:{topic}");
        self.require_capability(self.mount_tenant(), &cap)?;
        let api = self.clone();
        self.kernel.events().handle_bail_in(
            self.scope(),
            self.plugin_id.clone(),
            topic,
            priority,
            Arc::new(move |env| {
                let (api, cap, handler) = (api.clone(), cap.clone(), handler.clone());
                Box::pin(async move {
                    api.check_operation(&env.to_principal(), &cap).await?;
                    handler(env).await
                })
            }),
            &self.effects,
        )
    }

    fn request_envelope(
        &self,
        principal: &PrincipalContext,
        topic: String,
        payload: Value,
    ) -> RuntimeResult<EventEnvelope> {
        self.require_capability(&principal.tenant_id, &format!("event:request:{topic}"))?;
        Ok(EventEnvelope::new(
            topic,
            self.plugin_id.clone(),
            principal,
            payload,
        ))
    }

    pub async fn events_bail(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<Option<Value>> {
        let env = self.request_envelope(principal, topic.into(), payload)?;
        self.kernel
            .events()
            .request_bail_in(self.scope(), env)
            .await
    }

    pub async fn events_request(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<Value> {
        let env = self.request_envelope(principal, topic.into(), payload)?;
        self.kernel.events().request_in(self.scope(), env).await
    }

    /// Acquire a resource and bind its one-shot release to this instance.
    /// Arm cleanup before the first await so a timed-out activation can undo
    /// work performed by a provider that has not yet returned a reply.
    pub async fn events_request_with_cleanup(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
        cleanup_topic: impl Into<String>,
        cleanup_payload: Value,
    ) -> RuntimeResult<Value> {
        let request = self.request_envelope(principal, topic.into(), payload)?;
        let cleanup = self.request_envelope(principal, cleanup_topic.into(), cleanup_payload)?;
        let bus = self.kernel.events().clone();
        let scope = self.scope().clone();
        let (open, close) = bus.request_pair_ids(&scope, &request, &cleanup.topic)?;
        let permissions = self.kernel.permissions().clone();
        let handle = self
            .effects
            .try_push_async(move || async move {
                // Only this pre-authorized envelope can run while Disposing.
                // Revocation still takes effect before dispatch.
                let cap = format!("event:request:{}", cleanup.topic);
                if permissions
                    .check_plugin_capability(&cleanup.source_plugin, &cleanup.tenant_id, &cap)
                    .is_ok()
                {
                    let _ = bus.request_bound(&scope, cleanup, close).await;
                }
            })
            .ok_or_else(|| RuntimeError::Other("plugin is already disposing".into()))?;
        let result = self
            .kernel
            .events()
            .request_bound(self.scope(), request, open)
            .await;
        if result.is_err() {
            // A rejected acquisition must not release an existing resource.
            handle.unlink();
        }
        result
    }

    /// Fail closed when the nearest provider is not the requested owner.
    pub async fn events_request_to(
        &self,
        principal: &PrincipalContext,
        expected_plugin_id: &str,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<Value> {
        let env = self.request_envelope(principal, topic.into(), payload)?;
        self.kernel
            .events()
            .request_to_in(self.scope(), expected_plugin_id, env)
            .await
    }

    pub fn events_intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
        middleware: EventInterceptor,
    ) -> RuntimeResult<()> {
        let topic = topic.into();
        let cap = format!("event:intercept:{topic}");
        self.require_capability(self.mount_tenant(), &cap)?;
        let short_circuit = self.manifest.schema_version == PLUGIN_SCHEMA_VERSION_V2
            || self
                .manifest
                .events
                .intercepts
                .iter()
                .any(|entry| entry.topic == topic && entry.short_circuit);
        let api = self.clone();
        self.kernel.events().intercept_checked_in(
            self.scope(),
            topic,
            priority,
            short_circuit,
            Arc::new(move |env, next| {
                let (api, cap, handler) = (api.clone(), cap.clone(), middleware.clone());
                Box::pin(async move {
                    api.check_operation(&env.to_principal(), &cap).await?;
                    handler(env, next).await
                })
            }),
            &self.effects,
        );
        Ok(())
    }

    pub async fn events_run_intercept(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        let env = self.request_envelope(principal, topic.into(), payload)?;
        self.kernel
            .events()
            .run_intercept_in(self.scope(), env, terminal)
            .await
    }
}
