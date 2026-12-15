//! Fail-Closed `ScopedHostApi` handle passed to every `ZeroPrivilegePlugin` (`wasm32-clean`).

use std::sync::Arc;

use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::{EffectStack, EffectState};
use crate::event_bus::{EventEnvelope, EventInterceptor, EventRequestHandler, EventSubscriber};
use crate::host_api::HostKernel;
use crate::host_ports::{
    HostModelBinding, HostModelMetadata, SandboxAvailability, SandboxExecRequest, SandboxExecResult,
};
use crate::manifest::{PluginManifestV2, PluginRouteSpec, RouteAuthMode};
use crate::routes::{normalize_relative_path, PluginRouteHandler, RegisteredRouteInfo};
use crate::security::PrincipalContext;
use crate::volatile::{SettingsLookupContext, Volatile};
use crate::waterfall::WaterfallTerminal;
use crate::ws_routes::{auth_mode_is_at_least_as_strict, ScopedWsHandler, ScopedWsPort};

/// The ONLY Host handle exposed to plugins during `activate(&self, host)`.
///
/// Every method enforces Fail-Closed capability checks against
/// [`crate::PermissionGrantTable`] and strict `(tenant_id, plugin_id)` isolation.
#[derive(Clone)]
pub struct ScopedHostApi {
    pub(crate) plugin_id: String,
    pub(crate) manifest: PluginManifestV2,
    pub(crate) effects: EffectStack,
    pub(crate) config_cell: Arc<Volatile<Value>>,
    pub(crate) kernel: HostKernel,
}

impl ScopedHostApi {
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn runtime_profile(&self) -> &str {
        self.kernel.context().label()
    }

    pub fn manifest(&self) -> &PluginManifestV2 {
        &self.manifest
    }

    pub fn effects(&self) -> &EffectStack {
        &self.effects
    }

    /// Validate a live grant before accessing a private native resource.
    pub fn require_capability(&self, tenant_id: &str, capability: &str) -> RuntimeResult<()> {
        self.kernel
            .permissions()
            .check_plugin_capability(&self.plugin_id, tenant_id, capability)
            .map_err(|reason| RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: capability.to_string(),
                reason,
            })
    }

    // ---- Events API ----

    pub async fn events_publish(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<usize> {
        let topic = topic.into();
        self.require_capability(&principal.tenant_id, &format!("event:publish:{topic}"))?;
        let env = EventEnvelope::new(topic, self.plugin_id.clone(), principal, payload);
        Ok(self.kernel.events().publish(env).await)
    }

    pub fn events_subscribe(
        &self,
        pattern: impl Into<String>,
        tenant_scope: impl Into<String>,
        handler: EventSubscriber,
    ) -> RuntimeResult<()> {
        let pattern = pattern.into();
        let tenant_scope = tenant_scope.into();
        self.require_capability(&tenant_scope, &format!("event:subscribe:{pattern}"))?;
        self.kernel.events().subscribe(
            self.plugin_id.clone(),
            pattern,
            tenant_scope,
            handler,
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
        self.require_capability("default", &format!("event:handle:{topic}"))?;
        self.kernel
            .events()
            .handle(self.plugin_id.clone(), topic, handler, &self.effects)
    }

    pub async fn events_request(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<Value> {
        let topic = topic.into();
        self.require_capability(&principal.tenant_id, &format!("event:request:{topic}"))?;
        let env = EventEnvelope::new(topic, self.plugin_id.clone(), principal, payload);
        self.kernel.events().request(env).await
    }

    /// Like `events_request`, but fail closed if a different provider handles the topic.
    pub async fn events_request_to(
        &self,
        principal: &PrincipalContext,
        expected_plugin_id: &str,
        topic: impl Into<String>,
        payload: Value,
    ) -> RuntimeResult<Value> {
        let topic = topic.into();
        self.require_capability(&principal.tenant_id, &format!("event:request:{topic}"))?;
        let env = EventEnvelope::new(topic, self.plugin_id.clone(), principal, payload);
        self.kernel
            .events()
            .request_to(expected_plugin_id, env)
            .await
    }

    pub fn events_intercept(
        &self,
        topic: impl Into<String>,
        priority: i32,
        middleware: EventInterceptor,
    ) -> RuntimeResult<()> {
        let topic = topic.into();
        self.require_capability("default", &format!("event:intercept:{topic}"))?;
        self.kernel
            .events()
            .intercept(topic, priority, middleware, &self.effects);
        Ok(())
    }

    pub async fn events_run_intercept(
        &self,
        principal: &PrincipalContext,
        topic: impl Into<String>,
        payload: Value,
        terminal: WaterfallTerminal<EventEnvelope, Value, RuntimeError>,
    ) -> RuntimeResult<Value> {
        let topic = topic.into();
        self.require_capability(&principal.tenant_id, &format!("event:request:{topic}"))?;
        let env = EventEnvelope::new(topic, self.plugin_id.clone(), principal, payload);
        self.kernel.events().run_intercept(env, terminal).await
    }

    // ---- Routes API ----

    /// Register an HTTP handler for a route declared in `manifest.routes`.
    /// Mounted strictly at `/api/v1/p/{plugin_id}{path}` and auto-unregistered on dispose.
    pub fn routes_register(
        &self,
        method: &str,
        relative_path: &str,
        handler: PluginRouteHandler,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        let method_upper = method.trim().to_ascii_uppercase();
        let spec = self
            .manifest
            .routes
            .iter()
            .find(|r| {
                r.method.eq_ignore_ascii_case(&method_upper) && r.path == relative_path
            })
            .ok_or_else(|| {
                let cap = format!("route:register:{relative_path}");
                let reason = format!(
                    "route '{method_upper} {relative_path}' is not declared in plugin '{}' manifest",
                    self.plugin_id
                );
                self.kernel
                    .permissions()
                    .record_audit(&self.plugin_id, "default", &cap, false, &reason);
                RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap,
                    reason,
                }
            })?;

        self.require_capability("default", &format!("route:register:{relative_path}"))?;
        self.kernel
            .routes()
            .register(&self.plugin_id, spec, handler, &self.effects)
    }

    /// Register a transport-agnostic WebSocket handler for a `WS` route declared
    /// in `manifest.routes`. Enforces Fail-Closed `route:register:{path}`, prevents
    /// auth/permission downgrade relative to the manifest, and unregisters on dispose.
    pub fn ws_register(
        &self,
        relative_path: &str,
        auth: RouteAuthMode,
        permission: Option<String>,
        handler: ScopedWsHandler,
    ) -> RuntimeResult<RegisteredRouteInfo> {
        let normalized_req = normalize_relative_path(relative_path)?;
        let cap = format!("route:register:{normalized_req}");
        let declared = self
            .manifest
            .routes
            .iter()
            .find(|r| {
                r.method.eq_ignore_ascii_case("WS")
                    && normalize_relative_path(&r.path).is_ok_and(|norm| norm == normalized_req)
            })
            .ok_or_else(|| {
                let reason = format!(
                    "WS route 'WS {normalized_req}' is not declared in plugin '{}' manifest",
                    self.plugin_id
                );
                self.kernel.permissions().record_audit(
                    &self.plugin_id,
                    "default",
                    &cap,
                    false,
                    &reason,
                );
                RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap.clone(),
                    reason,
                }
            })?;

        if !auth_mode_is_at_least_as_strict(declared.auth, auth) {
            let reason = format!(
                "WS route 'WS {normalized_req}' cannot weaken declared auth mode ({:?} -> {:?})",
                declared.auth, auth
            );
            self.kernel.permissions().record_audit(
                &self.plugin_id,
                "default",
                &cap,
                false,
                &reason,
            );
            return Err(RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: cap,
                reason,
            });
        }

        if let Some(declared_perm) = declared.permission.as_deref() {
            if permission.as_deref() != Some(declared_perm) {
                let reason = format!(
                    "WS route 'WS {normalized_req}' cannot drop or alter declared permission '{declared_perm}'"
                );
                self.kernel.permissions().record_audit(
                    &self.plugin_id,
                    "default",
                    &cap,
                    false,
                    &reason,
                );
                return Err(RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap,
                    reason,
                });
            }
        }

        self.require_capability("default", &cap)?;

        let effective_spec = PluginRouteSpec {
            method: "WS".to_string(),
            path: normalized_req,
            auth,
            permission: permission.or_else(|| declared.permission.clone()),
            description: declared.description.clone(),
            request_schema: declared.request_schema.clone(),
            response_schema: declared.response_schema.clone(),
        };
        self.kernel.ws_routes().register_ws(
            &self.plugin_id,
            &effective_spec,
            handler,
            &self.effects,
        )
    }

    // ---- Isolated Settings API ----

    pub fn settings_cell(&self) -> Arc<Volatile<Value>> {
        Arc::clone(&self.config_cell)
    }

    pub fn settings_get(&self) -> Value {
        (*self.config_cell.get()).clone()
    }

    pub fn settings_resolve(&self, ctx: &SettingsLookupContext) -> Value {
        let ns = format!("plugin:{}", self.plugin_id);
        self.kernel
            .context()
            .settings()
            .resolve_scoped(&ns, ctx)
            .unwrap_or_else(|| (*self.config_cell.get()).clone())
    }

    pub fn settings_update(&self, value: Value) -> RuntimeResult<u64> {
        let ns = format!("plugin:{}", self.plugin_id);
        self.kernel
            .context()
            .settings()
            .update_checked(&ns, value, None)
            .map_err(RuntimeError::Other)
    }

    pub fn on_settings_change<F>(&self, cb: F)
    where
        F: Fn(&Value) + Send + Sync + 'static,
    {
        self.config_cell.subscribe(&self.effects, cb);
    }

    // ---- Isolated Secrets API ----

    pub async fn secret_get(&self, tenant_id: &str, key: &str) -> RuntimeResult<Option<String>> {
        self.require_capability(tenant_id, "secret:self")?;
        let port = self
            .kernel
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.get_secret(tenant_id, &self.plugin_id, key).await
    }

    pub async fn secret_set(&self, tenant_id: &str, key: &str, value: &str) -> RuntimeResult<()> {
        self.require_capability(tenant_id, "secret:self")?;
        let port = self
            .kernel
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.set_secret(tenant_id, &self.plugin_id, key, value)
            .await
    }

    pub async fn secret_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.require_capability(tenant_id, "secret:self")?;
        let port = self
            .kernel
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.delete_secret(tenant_id, &self.plugin_id, key).await
    }

    // ---- Isolated KV Storage API ----

    pub async fn storage_get(&self, tenant_id: &str, key: &str) -> RuntimeResult<Option<Value>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.get_value(tenant_id, &self.plugin_id, key).await
    }

    pub async fn storage_set(&self, tenant_id: &str, key: &str, value: Value) -> RuntimeResult<()> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.set_value(tenant_id, &self.plugin_id, key, value).await
    }

    pub async fn storage_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.delete_value(tenant_id, &self.plugin_id, key).await
    }

    pub async fn storage_list(&self, tenant_id: &str, prefix: &str) -> RuntimeResult<Vec<String>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self.kernel.storage_port()?;
        port.list_keys(tenant_id, &self.plugin_id, prefix).await
    }

    // ---- Capability-Gated Zero-Copy Active Model Binding ----

    /// Bind the active zero-copy model handle inside the Host kernel (requires `"llm:bind"`).
    /// Automatically cleared by the Host's O(1) `EffectStack` disposer when this plugin unloads.
    pub fn model_bind<T: Send + Sync + 'static>(
        &self,
        provider: impl Into<String>,
        model: impl Into<String>,
        llm_intelligence: bool,
        context_limit: Option<usize>,
        handle: Arc<T>,
    ) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active model",
                self.plugin_id
            )));
        }
        self.require_capability("default", "llm:bind")?;
        let binding = HostModelBinding::new(
            self.plugin_id.clone(),
            provider,
            model,
            llm_intelligence,
            context_limit,
            handle,
        );
        self.kernel.set_active_model(&self.effects, binding)
    }

    /// Read the currently bound active model handle from the Host kernel (requires `"llm:use"`).
    pub fn model_current<T: Send + Sync + 'static>(
        &self,
    ) -> RuntimeResult<Option<(HostModelMetadata, Arc<T>)>> {
        self.require_capability("default", "llm:use")?;
        let Some(binding) = self.kernel.active_model_binding() else {
            return Ok(None);
        };
        let handle = binding.downcast::<T>().ok_or_else(|| {
            RuntimeError::Other(format!(
                "bound model handle owned by '{}' does not match requested type",
                binding.metadata.owner_plugin
            ))
        })?;
        Ok(Some((binding.metadata, handle)))
    }

    // ---- Host Security & Sandbox Primitives ----

    pub fn check_principal_permission(
        &self,
        principal: &PrincipalContext,
        required_permission: &str,
    ) -> RuntimeResult<()> {
        self.kernel
            .permissions()
            .check_principal_permission(principal, required_permission)
            .map_err(|reason| RuntimeError::PermissionDenied {
                plugin: self.plugin_id.clone(),
                capability: required_permission.to_string(),
                reason,
            })
    }

    pub async fn sandbox_exec(
        &self,
        principal: &PrincipalContext,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let port = self
            .kernel
            .sandbox_port()
            .ok_or_else(|| RuntimeError::Other("host sandbox engine is not attached".into()))?;
        port.exec(principal, &self.plugin_id, request).await
    }

    pub async fn sandbox_image_available(
        &self,
        principal: &PrincipalContext,
        image: &str,
    ) -> RuntimeResult<bool> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let Some(port) = self.kernel.sandbox_port() else {
            return Ok(false);
        };
        port.docker_image_available(image).await
    }

    pub async fn sandbox_availability(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<SandboxAvailability> {
        self.require_capability(&principal.tenant_id, "sandbox:exec")?;
        let Some(port) = self.kernel.sandbox_port() else {
            return Ok(SandboxAvailability::default());
        };
        port.availability().await
    }

    // ---- Lifecycle Cleanup ----

    pub fn on_dispose_sync<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        self.effects.push_sync(f);
    }

    pub fn on_dispose_async<F, Fut>(&self, f: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.effects.push_async(f);
    }
}
