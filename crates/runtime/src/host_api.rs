//! Zero-privilege Host Kernel and `ZeroPrivilegePlugin` lifecycle (`wasm32-clean`).
//!
//! Every plugin in AGI Stack -- whether pre-installed `native_module` or external
//! `wasm_js` / `mcp` / `declarative` -- activates through [`ZeroPrivilegePlugin`]
//! and receives ONLY a [`ScopedHostApi`] handle bound to its own `plugin_id`,
//! `EffectStack`, and Fail-Closed [`PermissionGrantTable`] grants.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

mod lifecycle;
mod policy_runs;
use crate::registry::Registry;
pub(crate) use lifecycle::release_retired;
pub use lifecycle::{LifecycleBatch, LifecycleView};
pub use policy_runs::PolicyRunGuard;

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
use crate::{EffectStack, EffectState, ScopePath};

pub use crate::host_ports::{
    HostModelBinding, HostModelMetadata, HostSandboxProviderBinding, HostSandboxProviderMetadata,
    InMemoryScopedStorage, SandboxAvailability, SandboxExecRequest, SandboxExecResult,
    SandboxFsEntry, SandboxFsOp, SandboxFsRequest, SandboxFsResult, ScopedSandboxPort,
    ScopedSecretPort, ScopedStoragePort,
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
    pub(crate) services: crate::scoped_api::service::Services,
    scope: ScopePath,
    lifecycle: Arc<Mutex<Option<lifecycle::Pending>>>,
    policy_runs: policy_runs::Admissions,
    context: Context,
    events: HostEventBus,
    routes: HostRouteRegistry,
    ws_routes: HostWsRouteRegistry,
    permissions: PermissionGrantTable,
    active_manifests: Arc<Registry<BTreeMap<String, PluginManifestV2>>>,
    secrets: Arc<RwLock<Option<Arc<dyn ScopedSecretPort>>>>,
    storage: Arc<RwLock<Arc<dyn ScopedStoragePort>>>,
    pub(crate) session_artifacts: Arc<std::sync::OnceLock<Arc<dyn crate::SessionArtifactPort>>>,
    pub(crate) journal: crate::journal::JournalPorts,
    sandbox: Arc<RwLock<Option<Arc<dyn ScopedSandboxPort>>>>,
    active_model: Arc<Registry<Option<HostModelBinding>>>,
    active_sandbox_provider: Arc<Registry<Option<HostSandboxProviderBinding>>>,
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
        let active_model = Arc::new(Registry::default());
        let mut events = HostEventBus::new();
        events.model_source = Arc::downgrade(&active_model);
        let permissions = PermissionGrantTable::new();
        let _ = events.execution_grants.set(permissions.clone());
        Self {
            services: Default::default(),
            scope: ScopePath::Global,
            lifecycle: Default::default(),
            policy_runs: Default::default(),
            context,
            events,
            routes: HostRouteRegistry::new(),
            ws_routes: HostWsRouteRegistry::new(),
            permissions,
            active_manifests: Default::default(),
            secrets: Arc::new(RwLock::new(None)),
            storage: Arc::new(RwLock::new(Arc::new(InMemoryScopedStorage::new()))),
            session_artifacts: Default::default(),
            journal: Default::default(),
            sandbox: Arc::new(RwLock::new(None)),
            active_model,
            active_sandbox_provider: Default::default(),
        }
    }

    pub fn scope(&self) -> &ScopePath {
        &self.scope
    }

    /// Create one authenticated child layer. Share the event bus, but never
    /// inherit grants, credentials, model handles, storage or public routes.
    /// The host may explicitly attach ports appropriate to the child.
    pub async fn open_scope(&self, scope: ScopePath) -> RuntimeResult<Self> {
        scope.validate().map_err(RuntimeError::Other)?;
        if scope.ancestors().get(1) != Some(&self.scope) {
            return Err(RuntimeError::Other("scope is not a direct child".into()));
        }
        let effects = EffectStack::new();
        let settings = self.context.settings().fork(scope.clone(), &effects)?;
        let context = Context::with_settings(self.context.label(), settings, effects.clone());
        let cleanup = effects.clone();
        let Some(handle) = self.context.effects().try_push_async(move || async move {
            cleanup.dispose().await;
        }) else {
            effects.dispose().await;
            return Err(RuntimeError::Other("parent scope has been disposed".into()));
        };
        effects.push_sync(move || {
            handle.unlink();
        });
        let mut child = Self::from_context(context);
        child.scope = scope;
        child.events = self.events.clone();
        Ok(child)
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

    pub fn storage_port(&self) -> RuntimeResult<Arc<dyn ScopedStoragePort>> {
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

    /// Resolves the binding admitted with this turn. Revocations always
    /// consult live authority, even while an older stream is draining.
    pub fn execution_model_handle<T: Send + Sync + 'static>(
        &self,
    ) -> Option<(HostModelMetadata, Arc<T>)> {
        if self.scope != ScopePath::Global {
            return None;
        }
        let binding = self
            .events
            .execution_model()
            .unwrap_or_else(|| self.active_model_binding())?;
        let tenant = self.events.execution_tenant().unwrap_or_else(|| "*".into());
        self.permissions
            .check_plugin_capability(&binding.metadata.owner_plugin, &tenant, "llm:bind")
            .ok()?;
        let handle = binding.downcast::<T>()?;
        Some((binding.metadata, handle))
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

    pub(crate) fn set_active_sandbox_provider(
        &self,
        effects: &crate::effect::EffectStack,
        binding: HostSandboxProviderBinding,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .active_sandbox_provider
            .write()
            .map_err(|_| RuntimeError::Other("active sandbox provider lock poisoned".into()))?;
        if effects.state() != crate::effect::EffectState::Active {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' is disposing or disposed; cannot bind active sandbox provider",
                binding.metadata.owner_plugin
            )));
        }
        *guard = Some(binding);
        Ok(())
    }

    pub(crate) fn active_sandbox_provider_binding(&self) -> Option<HostSandboxProviderBinding> {
        self.active_sandbox_provider
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Return metadata for the currently bound active cloud sandbox provider.
    pub fn active_sandbox_provider_metadata(&self) -> Option<HostSandboxProviderMetadata> {
        self.active_sandbox_provider
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|b| b.metadata.clone()))
    }

    /// Return both metadata and downcast handle for the currently bound active cloud sandbox provider.
    pub fn active_sandbox_provider_handle<T: Send + Sync + 'static>(
        &self,
    ) -> Option<(HostSandboxProviderMetadata, Arc<T>)> {
        let binding = self.active_sandbox_provider_binding()?;
        let typed = binding.downcast::<T>()?;
        Some((binding.metadata, typed))
    }

    /// Clear the active cloud sandbox provider binding if it is owned by `plugin_id`.
    pub fn clear_active_sandbox_provider_if_owner(&self, plugin_id: &str) {
        if let Ok(mut guard) = self.active_sandbox_provider.write() {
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
            if self.events.has_handler_in(&self.scope, topic) {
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
        self.mount_plugin_at_row(plugin, initial_config, granted_capabilities, None)
            .await
    }

    /// A profile may bind a factory to an additional row. Only the trusted
    /// manager selects its row ID and private resource namespace.
    pub async fn mount_plugin_at_row(
        &self,
        plugin: Arc<dyn ZeroPrivilegePlugin>,
        initial_config: Option<Value>,
        granted_capabilities: Option<Vec<String>>,
        instance: Option<(&str, &str)>,
    ) -> RuntimeResult<Fiber> {
        if self.context.effects().state() != EffectState::Active {
            return Err(RuntimeError::Other(
                "cannot mount into a closed scope".into(),
            ));
        }
        let mut manifest = plugin.manifest();
        manifest
            .validate()
            .map_err(|reason| RuntimeError::PluginMountFailed {
                plugin: manifest.id.clone(),
                reason,
            })?;

        let package_id = manifest.id.clone();
        let resource_id = if let Some((row_id, namespace)) = instance {
            if !manifest.multi_instance
                || !crate::is_valid_plugin_id(row_id)
                || row_id == package_id
                || !namespace.starts_with("_row_")
                || !namespace
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(RuntimeError::Other(
                    "invalid plugin instance binding".into(),
                ));
            }
            manifest.id = row_id.into();
            namespace.to_owned()
        } else {
            package_id.clone()
        };

        for dep in manifest.required_dependency_targets() {
            if !self.is_dependency_satisfied(&dep) {
                return Err(RuntimeError::MissingDependency {
                    plugin: manifest.id.clone(),
                    dependency: dep,
                });
            }
        }

        let grants = granted_capabilities.unwrap_or_else(|| manifest.permissions.required.clone());
        let adapter = ZeroPrivilegeFiberAdapter {
            package_id,
            resource_id,
            grants,
            plugin,
            manifest: manifest.clone(),
            initial_config,
            kernel: self.clone(),
        };
        let fiber = self.transition(self.context.mount(adapter)).await?;

        let activated_env = EventEnvelope::new(
            "host.plugin.activated",
            "host",
            &self.lifecycle_principal(),
            json!({
                "plugin_id": manifest.id,
                "version": manifest.version,
                "runtime_kind": manifest.runtime.kind.as_str(),
            }),
        );
        self.announce(&manifest.id, activated_env).await;

        Ok(fiber)
    }

    // The desktop authority is local to the system tenant. Its subscribers
    // must be able to request a fresh snapshot within the same execution.
    fn lifecycle_principal(&self) -> PrincipalContext {
        let mut principal = PrincipalContext::system();
        if let Some(tenant) = self.scope.tenant_id() {
            principal.tenant_id = tenant.to_owned();
        } else if self.context.label() != "desktop" {
            principal.tenant_id = "*".into();
        }
        principal
    }

    /// Unload a plugin honoring pure dependency-graph integrity (zero privileged plugins).
    pub async fn unload_plugin(
        &self,
        plugin_id: &str,
        cascade: bool,
    ) -> RuntimeResult<Vec<String>> {
        let unloaded = self
            .transition(self.context.unload_plugin_checked(plugin_id, cascade))
            .await?;
        let principal = self.lifecycle_principal();
        for id in &unloaded {
            let deactivated_env = EventEnvelope::new(
                "host.plugin.deactivated",
                "host",
                &principal,
                json!({ "plugin_id": id }),
            );
            self.announce(id, deactivated_env).await;
        }
        Ok(unloaded)
    }

    pub async fn dispose(&self) {
        self.context.dispose().await;
    }
}

/// Uniform factory implemented by any statically-packaged `native_module` plugin.
///
/// Packaging a plugin in the single Rust binary grants ZERO extra privileges:
/// it still declares a complete [`PluginManifestV2`] and runs strictly through
/// [`ScopedHostApi`].
pub trait PluginFactory: Send + Sync {
    fn manifest(&self) -> PluginManifestV2;
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin>;
    /// A durable run may resume a pure policy from the other signed slot.
    fn retains_policy(&self) -> bool {
        false
    }
    /// Native service contract only. The guest cannot select a journal namespace
    /// or inspect another owner's checkpoint through lifecycle checks.
    fn journal_retention(&self) -> Option<crate::journal::JournalRetention> {
        None
    }
    fn policy_in_use(&self, _artifact: &str) -> RuntimeResult<bool> {
        Err(RuntimeError::Other(
            "durable policy registry unavailable".into(),
        ))
    }
    /// The portable contract before applying platform-specific restrictions.
    fn guest_contract(&self) -> PluginManifestV2 {
        self.manifest()
    }
    /// An earlier contract the service still implements with the guest's original grants.
    /// The kernel compares the complete authorization surface before accepting it.
    fn legacy_guest_contract(
        &self,
        _profile: &str,
        _base_version: &str,
    ) -> Option<PluginManifestV2> {
        None
    }
    fn readme_markdown(&self) -> Option<String> {
        None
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
    package_id: String,
    resource_id: String,
    grants: Vec<String>,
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
        // Context has reserved this ID and checked dependencies. A rejected
        // duplicate must never be able to replace another fiber's grants.
        self.kernel
            .permissions
            .set_plugin_grants(&plugin_id, self.grants.clone());
        let ns = format!("plugin:{plugin_id}");
        let settings = self.kernel.effective_settings(&self.manifest);
        let schema = settings
            .schema
            .clone()
            .unwrap_or_else(|| json!({ "type": "object" }));
        let config_cell = ctx.register_settings(SettingsNamespaceSpec {
            namespace: ns,
            title: self.manifest.name.clone(),
            description: self.manifest.description.clone(),
            json_schema: schema,
            default_value: settings.defaults.clone(),
            secret_fields: self.manifest.settings.effective_secret_fields(),
        });
        if let Some(init_cfg) = &self.initial_config {
            if init_cfg != &settings.defaults {
                config_cell.set(init_cfg.clone());
            }
        }

        // Register plugin-declared domain RBAC permissions (reversibly bound to EffectStack).
        self.kernel.permissions.register_declared_permissions(
            &self.package_id,
            &self.manifest.permissions.declares,
            ctx.effects(),
        );

        self.kernel.events.register_metadata_only_in(
            self.kernel.scope(),
            &plugin_id,
            &self.manifest.events.metadata_only_topics,
            ctx.effects(),
        );

        // Register event topic catalog entries declared by the plugin.
        for pub_spec in &self.manifest.events.publishes {
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: self.manifest.publish_mode(&pub_spec.topic),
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
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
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
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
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
            self.kernel.events.register_catalog_entry_in(
                self.kernel.scope(),
                TopicCatalogEntry {
                    mode: None,
                    topic: intercept_spec.topic.clone(),
                    kind: TopicKind::Intercept,
                    owner_plugin: plugin_id.clone(),
                    description: intercept_spec.description.clone(),
                    schema: None,
                },
                ctx.effects(),
            );
        }

        // O(1) automatic teardown of any active model or sandbox provider binding owned by this plugin.
        let model_cleanup_kernel = self.kernel.clone();
        let model_owner_id = plugin_id.clone();
        ctx.effects().push_registration(move || {
            model_cleanup_kernel.clear_active_model_if_owner(&model_owner_id);
            model_cleanup_kernel.clear_active_sandbox_provider_if_owner(&model_owner_id);
        });

        let scoped_api = ScopedHostApi {
            service: None,
            package_id: self.package_id.clone(),
            resource_id: self.resource_id.clone(),
            plugin_id: plugin_id.clone(),
            manifest: self.manifest.clone(),
            effects: ctx.effects().clone(),
            config_cell,
            kernel: self.kernel.clone(),
        };

        self.kernel
            .context()
            .plugin_registry()
            .attach_effects(&plugin_id, ctx.effects());
        self.plugin.activate(&scoped_api).await?;

        // Track active manifest (removed automatically when Fiber EffectStack disposes).
        if let Ok(mut guard) = self.kernel.active_manifests.write() {
            guard.insert(plugin_id.clone(), self.manifest.clone());
        }
        let manifests_ref = Arc::clone(&self.kernel.active_manifests);
        ctx.effects().push_registration(move || {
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
