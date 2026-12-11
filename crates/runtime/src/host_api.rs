//! Zero-privilege Host Kernel and `ScopedHostApi` (`wasm32-clean`).
//!
//! Every plugin in AGI Stack -- whether pre-installed `native_module` or external
//! `wasm_js` / `mcp` / `declarative` -- activates through [`ZeroPrivilegePlugin`]
//! and receives ONLY a [`ScopedHostApi`] handle bound to its own `plugin_id`,
//! `EffectStack`, and Fail-Closed [`PermissionGrantTable`] grants.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::{Context, Fiber, Plugin, RuntimeError, RuntimeResult};
use crate::effect::EffectStack;
use crate::event_bus::{
    EventEnvelope, EventInterceptor, EventRequestHandler, EventSubscriber, HostEventBus,
    TopicCatalogEntry, TopicKind,
};
use crate::manifest::PluginManifestV2;
use crate::plugin::PluginMetadata;
use crate::routes::{HostRouteRegistry, PluginRouteHandler, RegisteredRouteInfo};
use crate::security::{PermissionGrantTable, PrincipalContext};
use crate::volatile::{SettingsNamespaceSpec, Volatile};
use crate::waterfall::WaterfallTerminal;

/// Host-provided tenant-and-plugin-isolated encrypted secret store port.
#[async_trait]
pub trait ScopedSecretPort: Send + Sync {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>>;
    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()>;
    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool>;
}

/// Host-provided tenant-and-plugin-isolated KV storage port.
#[async_trait]
pub trait ScopedStoragePort: Send + Sync {
    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>>;
    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()>;
    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool>;
    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxExecRequest {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub allow_network: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Host-owned execution confinement port (OS bwrap/Landlock/Seatbelt or Docker).
#[async_trait]
pub trait ScopedSandboxPort: Send + Sync {
    async fn exec(
        &self,
        principal: &PrincipalContext,
        plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult>;
}

type ScopedKvMap = BTreeMap<(String, String, String), Value>;

/// Pure in-memory default [`ScopedStoragePort`] (wasm32-clean).
#[derive(Clone, Default)]
pub struct InMemoryScopedStorage {
    data: Arc<RwLock<ScopedKvMap>>,
}

impl InMemoryScopedStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ScopedStoragePort for InMemoryScopedStorage {
    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>> {
        let guard = self
            .data
            .read()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .get(&(
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ))
            .cloned())
    }

    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        guard.insert(
            (
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ),
            value,
        );
        Ok(())
    }

    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let mut guard = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .remove(&(
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ))
            .is_some())
    }

    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        let guard = self
            .data
            .read()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .keys()
            .filter(|(t, p, k)| t == tenant_id && p == plugin_id && k.starts_with(prefix))
            .map(|(_, _, k)| k.clone())
            .collect())
    }
}

/// Unified Host Microkernel owning strictly the 5 Host responsibilities:
/// 1. Plugin lifecycle (`Context` fibers + `EffectStack` + active manifests)
/// 2. Event-driven IPC & event management (`HostEventBus`)
/// 3. Dynamic route registration & management (`HostRouteRegistry`)
/// 4. Security, permissions, scoped secrets & sandbox primitives (`PermissionGrantTable`)
/// 5. UI & settings assembly metadata (`active_manifests` + `SettingsRegistry`)
#[derive(Clone)]
pub struct HostKernel {
    context: Context,
    events: HostEventBus,
    routes: HostRouteRegistry,
    permissions: PermissionGrantTable,
    active_manifests: Arc<RwLock<BTreeMap<String, PluginManifestV2>>>,
    secrets: Arc<RwLock<Option<Arc<dyn ScopedSecretPort>>>>,
    storage: Arc<RwLock<Arc<dyn ScopedStoragePort>>>,
    sandbox: Arc<RwLock<Option<Arc<dyn ScopedSandboxPort>>>>,
}

impl std::fmt::Debug for HostKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKernel")
            .field("label", &self.context.label())
            .field("events", &self.events)
            .field("routes", &self.routes)
            .field("permissions", &self.permissions)
            .finish()
    }
}

impl HostKernel {
    pub fn new(label: impl Into<String>) -> Self {
        Self::from_context(Context::root(label))
    }

    pub fn from_context(context: Context) -> Self {
        Self {
            context,
            events: HostEventBus::new(),
            routes: HostRouteRegistry::new(),
            permissions: PermissionGrantTable::new(),
            active_manifests: Arc::new(RwLock::new(BTreeMap::new())),
            secrets: Arc::new(RwLock::new(None)),
            storage: Arc::new(RwLock::new(Arc::new(InMemoryScopedStorage::new()))),
            sandbox: Arc::new(RwLock::new(None)),
        }
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub fn events(&self) -> &HostEventBus {
        &self.events
    }

    pub fn routes(&self) -> &HostRouteRegistry {
        &self.routes
    }

    pub fn permissions(&self) -> &PermissionGrantTable {
        &self.permissions
    }

    pub fn attach_secret_port(&self, port: Arc<dyn ScopedSecretPort>) {
        if let Ok(mut guard) = self.secrets.write() {
            *guard = Some(port);
        }
    }

    pub fn attach_storage_port(&self, port: Arc<dyn ScopedStoragePort>) {
        if let Ok(mut guard) = self.storage.write() {
            *guard = port;
        }
    }

    pub fn attach_sandbox_port(&self, port: Arc<dyn ScopedSandboxPort>) {
        if let Ok(mut guard) = self.sandbox.write() {
            *guard = Some(port);
        }
    }

    pub fn active_manifests(&self) -> Vec<PluginManifestV2> {
        self.active_manifests
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn active_manifest(&self, plugin_id: &str) -> Option<PluginManifestV2> {
        self.active_manifests
            .read()
            .ok()
            .and_then(|g| g.get(plugin_id).cloned())
    }

    /// Check whether a logical capability, event topic, or plugin ID is currently satisfied.
    pub fn is_dependency_satisfied(&self, target: &str) -> bool {
        if self.context.plugin_registry().has_capability(target) {
            return true;
        }
        if let Some(topic) = target.strip_prefix("event:") {
            if self.events.has_handler(topic) {
                return true;
            }
        }
        self.active_manifests
            .read()
            .map(|g| g.values().any(|m| m.provides.iter().any(|p| p == target)))
            .unwrap_or(false)
    }

    /// Activate any [`ZeroPrivilegePlugin`] using the exact same lifecycle, schema
    /// validation, dependency check, Fail-Closed permission grant table, and
    /// reversible [`EffectStack`] teardown.
    pub async fn mount_plugin(
        &self,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
        initial_config: Option<Value>,
        granted_capabilities: Option<Vec<String>>,
    ) -> RuntimeResult<Fiber> {
        let manifest = plugin.manifest();
        manifest
            .validate()
            .map_err(|reason| RuntimeError::PluginMountFailed {
                plugin: manifest.id.clone(),
                reason,
            })?;

        for dep in manifest.required_dependency_targets() {
            if !self.is_dependency_satisfied(&dep) {
                return Err(RuntimeError::MissingDependency {
                    plugin: manifest.id.clone(),
                    dependency: dep,
                });
            }
        }

        let grants = granted_capabilities.unwrap_or_else(|| manifest.permissions.required.clone());
        self.permissions
            .set_plugin_grants(manifest.id.clone(), grants);

        let adapter = ZeroPrivilegeFiberAdapter {
            plugin,
            manifest: manifest.clone(),
            initial_config,
            kernel: self.clone(),
        };
        let fiber = self.context.mount(adapter).await?;

        let principal = PrincipalContext::system();
        let _ = self
            .events
            .publish(EventEnvelope::new(
                "host.plugin.activated",
                "host",
                &principal,
                json!({
                    "plugin_id": manifest.id,
                    "version": manifest.version,
                    "runtime_kind": manifest.runtime.kind.as_str(),
                }),
            ))
            .await;

        Ok(fiber)
    }

    /// Unload a plugin honoring pure dependency-graph integrity (zero privileged plugins).
    pub async fn unload_plugin(
        &self,
        plugin_id: &str,
        cascade: bool,
    ) -> RuntimeResult<Vec<String>> {
        let unloaded = self
            .context
            .unload_plugin_checked(plugin_id, cascade)
            .await?;
        let principal = PrincipalContext::system();
        for id in &unloaded {
            let _ = self
                .events
                .publish(EventEnvelope::new(
                    "host.plugin.deactivated",
                    "host",
                    &principal,
                    json!({ "plugin_id": id }),
                ))
                .await;
        }
        Ok(unloaded)
    }

    pub async fn dispose(&self) {
        self.context.dispose().await;
    }
}

/// The ONLY Host handle exposed to plugins during `activate(&self, host)`.
///
/// Every method enforces Fail-Closed capability checks against
/// [`PermissionGrantTable`] and strict `(tenant_id, plugin_id)` isolation.
#[derive(Clone)]
pub struct ScopedHostApi {
    plugin_id: String,
    manifest: PluginManifestV2,
    effects: EffectStack,
    config_cell: Arc<Volatile<Value>>,
    kernel: HostKernel,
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

    fn require_capability(&self, tenant_id: &str, capability: &str) -> RuntimeResult<()> {
        self.kernel
            .permissions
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
        Ok(self.kernel.events.publish(env).await)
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
        self.kernel.events.subscribe(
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
            .events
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
        self.kernel.events.request(env).await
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
            .events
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
        self.kernel.events.run_intercept(env, terminal).await
    }

    // ---- Routes API ----

    /// Register an HTTP/WS handler for a route declared in `manifest.routes`.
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
                    .permissions
                    .record_audit(&self.plugin_id, "default", &cap, false, &reason);
                RuntimeError::PermissionDenied {
                    plugin: self.plugin_id.clone(),
                    capability: cap,
                    reason,
                }
            })?;

        self.require_capability("default", &format!("route:register:{relative_path}"))?;
        self.kernel
            .routes
            .register(&self.plugin_id, spec, handler, &self.effects)
    }

    // ---- Isolated Settings API ----

    pub fn settings_cell(&self) -> Arc<Volatile<Value>> {
        Arc::clone(&self.config_cell)
    }

    pub fn settings_get(&self) -> Value {
        (*self.config_cell.get()).clone()
    }

    pub fn settings_update(&self, value: Value) -> RuntimeResult<u64> {
        let ns = format!("plugin:{}", self.plugin_id);
        self.kernel
            .context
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
            .secrets
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.get_secret(tenant_id, &self.plugin_id, key).await
    }

    pub async fn secret_set(&self, tenant_id: &str, key: &str, value: &str) -> RuntimeResult<()> {
        self.require_capability(tenant_id, "secret:self")?;
        let port = self
            .kernel
            .secrets
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.set_secret(tenant_id, &self.plugin_id, key, value)
            .await
    }

    pub async fn secret_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.require_capability(tenant_id, "secret:self")?;
        let port = self
            .kernel
            .secrets
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.delete_secret(tenant_id, &self.plugin_id, key).await
    }

    // ---- Isolated KV Storage API ----

    pub async fn storage_get(&self, tenant_id: &str, key: &str) -> RuntimeResult<Option<Value>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self
            .kernel
            .storage
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| RuntimeError::Other("storage lock poisoned".into()))?;
        port.get_value(tenant_id, &self.plugin_id, key).await
    }

    pub async fn storage_set(&self, tenant_id: &str, key: &str, value: Value) -> RuntimeResult<()> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self
            .kernel
            .storage
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| RuntimeError::Other("storage lock poisoned".into()))?;
        port.set_value(tenant_id, &self.plugin_id, key, value).await
    }

    pub async fn storage_delete(&self, tenant_id: &str, key: &str) -> RuntimeResult<bool> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self
            .kernel
            .storage
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| RuntimeError::Other("storage lock poisoned".into()))?;
        port.delete_value(tenant_id, &self.plugin_id, key).await
    }

    pub async fn storage_list(&self, tenant_id: &str, prefix: &str) -> RuntimeResult<Vec<String>> {
        self.require_capability(tenant_id, "storage:kv:self")?;
        let port = self
            .kernel
            .storage
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| RuntimeError::Other("storage lock poisoned".into()))?;
        port.list_keys(tenant_id, &self.plugin_id, prefix).await
    }

    // ---- Host Security & Sandbox Primitives ----

    pub fn check_principal_permission(
        &self,
        principal: &PrincipalContext,
        required_permission: &str,
    ) -> RuntimeResult<()> {
        self.kernel
            .permissions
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
            .sandbox
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("host sandbox engine is not attached".into()))?;
        port.exec(principal, &self.plugin_id, request).await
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

/// The single uniform trait implemented by every plugin in AGI Stack (zero privilege).
#[async_trait]
pub trait ZeroPrivilegePlugin: Send + Sync {
    fn manifest(&self) -> PluginManifestV2;
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()>;
}

/// Internal bridge mounting any [`ZeroPrivilegePlugin`] as a tracked `Fiber` on [`Context`].
struct ZeroPrivilegeFiberAdapter {
    plugin: Arc<dyn ZeroPrivilegePlugin>,
    manifest: PluginManifestV2,
    initial_config: Option<Value>,
    kernel: HostKernel,
}

#[async_trait]
impl Plugin for ZeroPrivilegeFiberAdapter {
    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn metadata(&self) -> PluginMetadata {
        let mut provides = self.manifest.provides.clone();
        for handled in &self.manifest.events.handles {
            let tag = format!("event:{}", handled.topic);
            if !provides.contains(&tag) {
                provides.push(tag);
            }
        }
        PluginMetadata {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            description: self.manifest.description.clone(),
            kind: self.manifest.runtime.kind,
            provides,
            inject: self.manifest.required_dependency_targets(),
            config_namespace: Some(format!("plugin:{}", self.manifest.id)),
        }
    }

    async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
        let plugin_id = self.manifest.id.clone();
        let ns = format!("plugin:{plugin_id}");
        let schema = self
            .manifest
            .settings
            .schema
            .clone()
            .unwrap_or_else(|| json!({ "type": "object" }));
        let config_cell = ctx.register_settings(SettingsNamespaceSpec {
            namespace: ns,
            title: self.manifest.name.clone(),
            description: self.manifest.description.clone(),
            json_schema: schema,
            default_value: self.manifest.settings.defaults.clone(),
            secret_fields: self.manifest.settings.secret_fields.clone(),
        });
        if let Some(init_cfg) = &self.initial_config {
            if init_cfg != &self.manifest.settings.defaults {
                config_cell.set(init_cfg.clone());
            }
        }

        // Register plugin-declared domain RBAC permissions (reversibly bound to EffectStack).
        self.kernel.permissions.register_declared_permissions(
            &plugin_id,
            &self.manifest.permissions.declares,
            ctx.effects(),
        );

        // Register event topic catalog entries declared by the plugin.
        for pub_spec in &self.manifest.events.publishes {
            self.kernel.events.register_catalog_entry(
                TopicCatalogEntry {
                    topic: pub_spec.topic.clone(),
                    kind: TopicKind::Publish,
                    owner_plugin: plugin_id.clone(),
                    description: pub_spec.description.clone(),
                    schema: pub_spec.payload_schema.clone(),
                },
                ctx.effects(),
            );
        }
        for sub_spec in &self.manifest.events.subscribes {
            self.kernel.events.register_catalog_entry(
                TopicCatalogEntry {
                    topic: sub_spec.topic.clone(),
                    kind: TopicKind::Subscribe,
                    owner_plugin: plugin_id.clone(),
                    description: sub_spec.description.clone(),
                    schema: None,
                },
                ctx.effects(),
            );
        }
        for handle_spec in &self.manifest.events.handles {
            self.kernel.events.register_catalog_entry(
                TopicCatalogEntry {
                    topic: handle_spec.topic.clone(),
                    kind: TopicKind::RequestReply,
                    owner_plugin: plugin_id.clone(),
                    description: handle_spec.description.clone(),
                    schema: handle_spec.input_schema.clone(),
                },
                ctx.effects(),
            );
        }
        for intercept_spec in &self.manifest.events.intercepts {
            self.kernel.events.register_catalog_entry(
                TopicCatalogEntry {
                    topic: intercept_spec.topic.clone(),
                    kind: TopicKind::Intercept,
                    owner_plugin: plugin_id.clone(),
                    description: intercept_spec.description.clone(),
                    schema: None,
                },
                ctx.effects(),
            );
        }

        let scoped_api = ScopedHostApi {
            plugin_id: plugin_id.clone(),
            manifest: self.manifest.clone(),
            effects: ctx.effects().clone(),
            config_cell,
            kernel: self.kernel.clone(),
        };

        self.plugin.activate(&scoped_api).await?;

        // Track active manifest (removed automatically when Fiber EffectStack disposes).
        if let Ok(mut guard) = self.kernel.active_manifests.write() {
            guard.insert(plugin_id.clone(), self.manifest.clone());
        }
        let manifests_ref = Arc::clone(&self.kernel.active_manifests);
        ctx.effects().push_sync(move || {
            if let Ok(mut guard) = manifests_ref.write() {
                guard.remove(&plugin_id);
            }
        });
        Ok(())
    }
}

/// Convenience helper for building a [`PluginRouteHandler`] from an async closure.
pub fn route_handler<F, Fut>(f: F) -> PluginRouteHandler
where
    F: Fn(crate::routes::PluginHttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = crate::routes::PluginHttpResponse> + Send + 'static,
{
    Arc::new(move |req| Box::pin(f(req)) as BoxFuture<'static, crate::routes::PluginHttpResponse>)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{PluginRouteSpec, PluginRuntimeKind, RouteAuthMode};
    use crate::routes::PluginHttpResponse;

    struct UnauthorizedPlugin;

    #[async_trait]
    impl ZeroPrivilegePlugin for UnauthorizedPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            // Declares NO permissions!
            PluginManifestV2::new("unauth", "Unauth", "1.0.0", PluginRuntimeKind::NativeModule)
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            let p = PrincipalContext::system();
            host.events_publish(&p, "forbidden.topic", json!({}))
                .await?;
            Ok(())
        }
    }

    struct EchoPlugin;

    #[async_trait]
    impl ZeroPrivilegePlugin for EchoPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "demo.echo",
                "Echo",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.provides = vec!["capability:echo".into()];
            m.permissions.required = vec![
                "event:handle:echo.ping".into(),
                "route:register:/ping".into(),
                "storage:kv:self".into(),
            ];
            m.routes.push(PluginRouteSpec {
                method: "GET".into(),
                path: "/ping".into(),
                auth: RouteAuthMode::Required,
                permission: None,
                description: "Echo ping".into(),
                request_schema: None,
                response_schema: None,
            });
            m
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            host.events_handle(
                "echo.ping",
                Arc::new(|env| Box::pin(async move { Ok(json!({ "pong": env.payload })) })),
            )?;
            host.routes_register(
                "GET",
                "/ping",
                route_handler(|_| async { PluginHttpResponse::ok_json(&json!({ "ok": true })) }),
            )?;
            host.storage_set("default", "status", json!("ready"))
                .await?;
            Ok(())
        }
    }

    #[test]
    fn zero_privilege_plugin_enforces_permissions_and_clean_teardown() {
        futures::executor::block_on(async {
            let kernel = HostKernel::new("test");
            // Plugin lacking permissions MUST fail closed even if NativeModule!
            assert!(kernel
                .mount_plugin(Arc::new(UnauthorizedPlugin), None, None)
                .await
                .is_err());

            // Properly declared plugin activates cleanly.
            kernel
                .mount_plugin(Arc::new(EchoPlugin), None, None)
                .await
                .unwrap();
            assert!(kernel
                .routes()
                .match_route("demo.echo", "GET", "/ping")
                .is_some());
            assert!(kernel.events().has_handler("echo.ping"));

            // Unloading tears down routes, event handlers, and active manifest cleanly.
            let unloaded = kernel.unload_plugin("demo.echo", false).await.unwrap();
            assert_eq!(unloaded, vec!["demo.echo"]);
            assert!(kernel
                .routes()
                .match_route("demo.echo", "GET", "/ping")
                .is_none());
            assert!(!kernel.events().has_handler("echo.ping"));
            assert!(kernel.active_manifest("demo.echo").is_none());
        });
    }
}
