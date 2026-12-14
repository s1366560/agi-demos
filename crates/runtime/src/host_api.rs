//! Zero-privilege Host Kernel and `ZeroPrivilegePlugin` lifecycle (`wasm32-clean`).
//!
//! Every plugin in AGI Stack -- whether pre-installed `native_module` or external
//! `wasm_js` / `mcp` / `declarative` -- activates through [`ZeroPrivilegePlugin`]
//! and receives ONLY a [`ScopedHostApi`] handle bound to its own `plugin_id`,
//! `EffectStack`, and Fail-Closed [`PermissionGrantTable`] grants.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::{json, Value};

use crate::context::{Context, Fiber, Plugin, RuntimeError, RuntimeResult};
use crate::event_bus::{EventEnvelope, HostEventBus, TopicCatalogEntry, TopicKind};
use crate::manifest::PluginManifestV2;
use crate::plugin::PluginMetadata;
use crate::routes::{HostRouteRegistry, PluginRouteHandler};
use crate::security::{PermissionGrantTable, PrincipalContext};
use crate::volatile::SettingsNamespaceSpec;
use crate::ws_routes::{HostWsRouteRegistry, ScopedWsPort};

pub use crate::host_ports::{
    HostModelBinding, HostModelMetadata, InMemoryScopedStorage, SandboxAvailability,
    SandboxExecRequest, SandboxExecResult, ScopedSandboxPort, ScopedSecretPort, ScopedStoragePort,
};
pub use crate::scoped_api::ScopedHostApi;

/// Unified Host Microkernel owning strictly the 5 Host responsibilities:
/// 1. Plugin lifecycle (`Context` fibers + `EffectStack` + active manifests)
/// 2. Event-driven IPC & event management (`HostEventBus`)
/// 3. Dynamic route & WebSocket registration (`HostRouteRegistry` + `HostWsRouteRegistry`)
/// 4. Security, permissions, scoped secrets & sandbox primitives (`PermissionGrantTable`)
/// 5. UI & settings assembly metadata (`active_manifests` + `SettingsRegistry`)
#[derive(Clone)]
pub struct HostKernel {
    context: Context,
    events: HostEventBus,
    routes: HostRouteRegistry,
    ws_routes: HostWsRouteRegistry,
    permissions: PermissionGrantTable,
    active_manifests: Arc<RwLock<BTreeMap<String, PluginManifestV2>>>,
    secrets: Arc<RwLock<Option<Arc<dyn ScopedSecretPort>>>>,
    storage: Arc<RwLock<Arc<dyn ScopedStoragePort>>>,
    pub(crate) journal: crate::journal::JournalPorts,
    sandbox: Arc<RwLock<Option<Arc<dyn ScopedSandboxPort>>>>,
    active_model: Arc<RwLock<Option<HostModelBinding>>>,
}

impl std::fmt::Debug for HostKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKernel")
            .field("label", &self.context.label())
            .field("events", &self.events)
            .field("routes", &self.routes)
            .field("ws_routes", &self.ws_routes)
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
            ws_routes: HostWsRouteRegistry::new(),
            permissions: PermissionGrantTable::new(),
            active_manifests: Arc::new(RwLock::new(BTreeMap::new())),
            secrets: Arc::new(RwLock::new(None)),
            storage: Arc::new(RwLock::new(Arc::new(InMemoryScopedStorage::new()))),
            journal: Default::default(),
            sandbox: Arc::new(RwLock::new(None)),
            active_model: Arc::new(RwLock::new(None)),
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

    pub fn ws_routes(&self) -> &HostWsRouteRegistry {
        &self.ws_routes
    }

    pub fn ws_port(&self) -> &dyn ScopedWsPort {
        &self.ws_routes
    }

    pub fn permissions(&self) -> &PermissionGrantTable {
        &self.permissions
    }

    pub fn attach_secret_port(&self, port: Arc<dyn ScopedSecretPort>) {
        if let Ok(mut guard) = self.secrets.write() {
            *guard = Some(port);
        }
    }

    pub fn secret_port(&self) -> Option<Arc<dyn ScopedSecretPort>> {
        self.secrets.read().ok().and_then(|g| g.clone())
    }

    pub async fn get_plugin_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        let port = self
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.get_secret(tenant_id, plugin_id, key).await
    }

    pub async fn set_plugin_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        let port = self
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.set_secret(tenant_id, plugin_id, key, value).await
    }

    pub async fn delete_plugin_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let port = self
            .secret_port()
            .ok_or_else(|| RuntimeError::Other("host secret vault is not attached".into()))?;
        port.delete_secret(tenant_id, plugin_id, key).await
    }

    pub fn attach_storage_port(&self, port: Arc<dyn ScopedStoragePort>) {
        if let Ok(mut guard) = self.storage.write() {
            *guard = port;
        }
    }

    pub(crate) fn storage_port(&self) -> RuntimeResult<Arc<dyn ScopedStoragePort>> {
        self.storage
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| RuntimeError::Other("storage lock poisoned".into()))
    }

    pub fn attach_sandbox_port(&self, port: Arc<dyn ScopedSandboxPort>) {
        if let Ok(mut guard) = self.sandbox.write() {
            *guard = Some(port);
        }
    }

    pub(crate) fn sandbox_port(&self) -> Option<Arc<dyn ScopedSandboxPort>> {
        self.sandbox.read().ok().and_then(|g| g.clone())
    }

    pub(crate) fn set_active_model(
        &self,
        effects: &crate::effect::EffectStack,
        binding: HostModelBinding,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .active_model
            .write()
            .map_err(|_| RuntimeError::Other("active model lock poisoned".into()))?;
        if effects.state() != crate::effect::EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active model",
                binding.metadata.owner_plugin
            )));
        }
        *guard = Some(binding);
        Ok(())
    }

    pub(crate) fn active_model_binding(&self) -> Option<HostModelBinding> {
        self.active_model.read().ok().and_then(|g| g.clone())
    }

    /// Return metadata for the currently bound active model (without exposing handle internals).
    pub fn active_model_metadata(&self) -> Option<HostModelMetadata> {
        self.active_model
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|b| b.metadata.clone()))
    }

    /// Return both metadata and downcast handle for the currently bound active model.
    pub fn active_model_handle<T: Send + Sync + 'static>(
        &self,
    ) -> Option<(HostModelMetadata, Arc<T>)> {
        let binding = self.active_model_binding()?;
        let typed = binding.downcast::<T>()?;
        Some((binding.metadata, typed))
    }

    /// Clear the active model binding if it is owned by `plugin_id`.
    pub fn clear_active_model_if_owner(&self, plugin_id: &str) {
        if let Ok(mut guard) = self.active_model.write() {
            if guard
                .as_ref()
                .is_some_and(|binding| binding.metadata.owner_plugin == plugin_id)
            {
                *guard = None;
            }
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
    /// reversible [`crate::EffectStack`] teardown.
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
        let mut activated_env = EventEnvelope::new(
            "host.plugin.activated",
            "host",
            &principal,
            json!({
                "plugin_id": manifest.id,
                "version": manifest.version,
                "runtime_kind": manifest.runtime.kind.as_str(),
            }),
        );
        activated_env.tenant_id = "*".to_string();
        let _ = self.events.publish(activated_env).await;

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
            let mut deactivated_env = EventEnvelope::new(
                "host.plugin.deactivated",
                "host",
                &principal,
                json!({ "plugin_id": id }),
            );
            deactivated_env.tenant_id = "*".to_string();
            let _ = self.events.publish(deactivated_env).await;
        }
        Ok(unloaded)
    }

    pub async fn dispose(&self) {
        self.context.dispose().await;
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
            secret_fields: self.manifest.settings.effective_secret_fields(),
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

        self.kernel.events.register_metadata_only(
            &plugin_id,
            &self.manifest.events.metadata_only_topics,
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

        // O(1) automatic teardown of any active model binding owned by this plugin.
        let model_cleanup_kernel = self.kernel.clone();
        let model_owner_id = plugin_id.clone();
        ctx.effects().push_sync(move || {
            model_cleanup_kernel.clear_active_model_if_owner(&model_owner_id);
        });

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
#[path = "host_api_tests.rs"]
mod tests;
