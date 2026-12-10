//! Cordis-inspired `Context`, `Fiber`, `Scope`, and `Plugin` lifecycle.
//!
//! - Every capability seam is identified by a compile-time [`SeamKey`] binding
//!   an immutable string id to a concrete trait object `Arc<K::Service>`.
//! - `ctx.provide::<K>(service)` binds a real service into the active scope and
//!   automatically records a generation-tagged reversible disposer on the owning
//!   `Fiber`'s [`EffectStack`].
//! - `ctx.child_scope("session:123")` creates an isolated child context that
//!   inherits parent capabilities, can override seams locally without mutating
//!   the parent, and unlinks cleanly from the parent stack on `dispose()`.
//! - `ctx.mount(plugin)` mounts a [`Plugin`] inside a tracked [`Fiber`] with
//!   `inject` dependency checks, automatic partial-mount rollback, and
//!   dependent-first reverse-topological unloading via `unload_plugin()`.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use thiserror::Error;

use crate::effect::EffectStack;
use crate::plugin::{FiberInfo, FiberState, PluginMetadata, PluginRegistry};
use crate::scope::ScopeTopology;
use crate::volatile::{SettingsNamespaceSpec, SettingsRegistry, Volatile};

/// Compile-time capability seam key binding a stable id to a service type.
pub trait SeamKey: Send + Sync + 'static {
    const ID: &'static str;
    type Service: ?Sized + Send + Sync + 'static;
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("missing required capability seam '{seam}'")]
    MissingSeam { seam: &'static str },
    #[error("capability seam '{seam}' already provided in this scope")]
    DuplicateSeam { seam: &'static str },
    #[error("plugin '{plugin}' is missing required dependency '{dependency}'")]
    MissingDependency { plugin: String, dependency: String },
    #[error("plugin '{plugin}' is already mounted")]
    DuplicatePlugin { plugin: String },
    #[error("plugin '{plugin}' is required by active dependent plugins: {}", dependents.join(", "))]
    ActiveDependents {
        plugin: String,
        dependents: Vec<String>,
    },
    #[error("permission denied for plugin '{plugin}' on '{capability}': {reason}")]
    PermissionDenied {
        plugin: String,
        capability: String,
        reason: String,
    },
    #[error("plugin '{plugin}' not found")]
    PluginNotFound { plugin: String },
    #[error("plugin '{plugin}' failed to mount: {reason}")]
    PluginMountFailed { plugin: String, reason: String },
    #[error("runtime error: {0}")]
    Other(String),
}

pub type RuntimeResult<T> = Result<T, RuntimeError>;

struct StoredService {
    generation: u64,
    seam_id: &'static str,
    type_id: TypeId,
    value: Box<dyn Any + Send + Sync>,
}

struct ScopeNode {
    label: String,
    parent: Option<Arc<ScopeNode>>,
    next_gen: AtomicU64,
    services: RwLock<BTreeMap<&'static str, Vec<StoredService>>>,
}

impl ScopeNode {
    fn new(label: impl Into<String>, parent: Option<Arc<ScopeNode>>) -> Arc<Self> {
        Arc::new(Self {
            label: label.into(),
            parent,
            next_gen: AtomicU64::new(1),
            services: RwLock::new(BTreeMap::new()),
        })
    }

    fn lookup<K: SeamKey>(&self) -> Option<Arc<K::Service>> {
        if let Ok(guard) = self.services.read() {
            if let Some(entry) = guard.get(K::ID).and_then(|stack| stack.last()) {
                if entry.type_id == TypeId::of::<Arc<K::Service>>() {
                    if let Some(svc) = entry.value.downcast_ref::<Arc<K::Service>>() {
                        return Some(Arc::clone(svc));
                    }
                }
            }
        }
        self.parent.as_ref().and_then(|p| p.lookup::<K>())
    }

    fn collect_seam_ids(&self, out: &mut Vec<&'static str>) {
        if let Some(parent) = &self.parent {
            parent.collect_seam_ids(out);
        }
        if let Ok(guard) = self.services.read() {
            for stack in guard.values() {
                if let Some(entry) = stack.last() {
                    if !out.contains(&entry.seam_id) {
                        out.push(entry.seam_id);
                    }
                }
            }
        }
    }

    fn has_seam_id(&self, seam_id: &str) -> bool {
        if let Ok(guard) = self.services.read() {
            if guard.get(seam_id).is_some_and(|stack| !stack.is_empty()) {
                return true;
            }
        }
        self.parent
            .as_ref()
            .is_some_and(|parent| parent.has_seam_id(seam_id))
    }
}

/// Handle to a mounted plugin or scoped runtime fiber. Disposing the fiber
/// unwinds every seam, hook, and subscription it registered in LIFO order.
#[derive(Clone, Debug)]
pub struct Fiber {
    id: String,
    name: String,
    effects: EffectStack,
    registry: PluginRegistry,
}

impl Fiber {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn effects(&self) -> &EffectStack {
        &self.effects
    }

    pub fn state(&self) -> FiberState {
        self.registry
            .get(&self.id)
            .map(|info| info.state)
            .unwrap_or_else(|| {
                if self.effects.is_disposed() {
                    FiberState::Disposed
                } else {
                    FiberState::Active
                }
            })
    }

    pub async fn dispose(&self) {
        let _ = self.registry.mark_unloading(&self.id);
        self.effects.dispose().await;
        self.registry.mark_disposed(&self.id);
    }
}

/// Composable microkernel execution context carrying scoped Capability Seams,
/// a shared [`SettingsRegistry`], a shared [`PluginRegistry`], [`ScopeTopology`],
/// and the owning [`EffectStack`].
#[derive(Clone)]
pub struct Context {
    scope: Arc<ScopeNode>,
    effects: EffectStack,
    settings: SettingsRegistry,
    plugins: PluginRegistry,
    topology: ScopeTopology,
    provided_seams_recorder: Option<Arc<Mutex<Vec<String>>>>,
}

impl Default for Context {
    fn default() -> Self {
        Self::root("root")
    }
}

impl Context {
    pub fn root(label: impl Into<String>) -> Self {
        Self {
            scope: ScopeNode::new(label, None),
            effects: EffectStack::new(),
            settings: SettingsRegistry::new(),
            plugins: PluginRegistry::new(),
            topology: ScopeTopology::new(),
            provided_seams_recorder: None,
        }
    }

    pub fn label(&self) -> &str {
        &self.scope.label
    }

    pub fn effects(&self) -> &EffectStack {
        &self.effects
    }

    pub fn settings(&self) -> &SettingsRegistry {
        &self.settings
    }

    pub fn plugin_registry(&self) -> &PluginRegistry {
        &self.plugins
    }

    pub fn topology(&self) -> &ScopeTopology {
        &self.topology
    }

    /// Create an isolated child scope that inherits all parent seams while
    /// keeping local overrides and cleanup effects strictly isolated.
    ///
    /// Disposing the child early automatically unlinks its cleanup closure from
    /// the parent [`EffectStack`] so ephemeral session scopes never leak memory.
    pub fn child_scope(&self, label: impl Into<String>) -> Self {
        let child_effects = EffectStack::new();
        let child = Self {
            scope: ScopeNode::new(label, Some(Arc::clone(&self.scope))),
            effects: child_effects.clone(),
            settings: self.settings.clone(),
            plugins: self.plugins.clone(),
            topology: self.topology.clone(),
            provided_seams_recorder: None,
        };
        let dispose_target = child_effects.clone();
        let parent_handle = self.effects.push_async(move || async move {
            dispose_target.dispose().await;
        });
        child_effects.push_sync(move || {
            parent_handle.unlink();
        });
        child
    }

    /// Provide a typed Capability Seam implementation in the current scope.
    /// Automatically unregisters on `effects.dispose()` unless superseded.
    pub fn provide<K: SeamKey>(&self, service: Arc<K::Service>) -> RuntimeResult<()> {
        let generation = self.scope.next_gen.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .scope
            .services
            .write()
            .map_err(|_| RuntimeError::Other("scope lock poisoned".into()))?;
        let stack = guard.entry(K::ID).or_default();
        if !stack.is_empty() {
            return Err(RuntimeError::DuplicateSeam { seam: K::ID });
        }
        stack.push(StoredService {
            generation,
            seam_id: K::ID,
            type_id: TypeId::of::<Arc<K::Service>>(),
            value: Box::new(service),
        });
        drop(guard);

        if let Some(rec) = &self.provided_seams_recorder {
            if let Ok(mut list) = rec.lock() {
                if !list.iter().any(|s| s == K::ID) {
                    list.push(K::ID.to_string());
                }
            }
        }

        let scope = Arc::clone(&self.scope);
        self.effects.push_sync(move || {
            if let Ok(mut guard) = scope.services.write() {
                if let Some(stack) = guard.get_mut(K::ID) {
                    stack.retain(|entry| entry.generation != generation);
                    if stack.is_empty() {
                        guard.remove(K::ID);
                    }
                }
            }
        });
        Ok(())
    }

    /// Override or replace a capability seam in the current scope (restoring any
    /// previous binding in this scope when disposed without clobbering newer overrides).
    pub fn override_seam<K: SeamKey>(&self, service: Arc<K::Service>) -> RuntimeResult<()> {
        let generation = self.scope.next_gen.fetch_add(1, Ordering::Relaxed);
        let mut guard = self
            .scope
            .services
            .write()
            .map_err(|_| RuntimeError::Other("scope lock poisoned".into()))?;
        guard.entry(K::ID).or_default().push(StoredService {
            generation,
            seam_id: K::ID,
            type_id: TypeId::of::<Arc<K::Service>>(),
            value: Box::new(service),
        });
        drop(guard);

        if let Some(rec) = &self.provided_seams_recorder {
            if let Ok(mut list) = rec.lock() {
                if !list.iter().any(|s| s == K::ID) {
                    list.push(K::ID.to_string());
                }
            }
        }

        let scope = Arc::clone(&self.scope);
        self.effects.push_sync(move || {
            if let Ok(mut guard) = scope.services.write() {
                if let Some(stack) = guard.get_mut(K::ID) {
                    stack.retain(|entry| entry.generation != generation);
                    if stack.is_empty() {
                        guard.remove(K::ID);
                    }
                }
            }
        });
        Ok(())
    }

    /// Look up an optional capability seam walking up parent scopes.
    pub fn get<K: SeamKey>(&self) -> Option<Arc<K::Service>> {
        self.scope.lookup::<K>()
    }

    /// Require a capability seam to be mounted in this scope or an ancestor.
    pub fn require<K: SeamKey>(&self) -> RuntimeResult<Arc<K::Service>> {
        self.get::<K>()
            .ok_or(RuntimeError::MissingSeam { seam: K::ID })
    }

    /// Check whether a capability seam identifier is active in this scope or an ancestor.
    pub fn has_seam(&self, seam_id: &str) -> bool {
        self.scope.has_seam_id(seam_id)
    }

    /// Return all visible seam identifiers from root through the current scope.
    pub fn active_seams(&self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        self.scope.collect_seam_ids(&mut ids);
        ids
    }

    /// Register a live settings namespace attached to this context's `EffectStack`.
    pub fn register_settings(
        &self,
        spec: SettingsNamespaceSpec,
    ) -> Arc<Volatile<serde_json::Value>> {
        self.settings.register(spec, &self.effects)
    }

    /// Snapshot all plugin fibers known to this context's runtime.
    pub fn list_fibers(&self) -> Vec<FiberInfo> {
        self.plugins.list()
    }

    /// Inspect a single plugin fiber by ID.
    pub fn fiber_info(&self, plugin_id: &str) -> Option<FiberInfo> {
        self.plugins.get(plugin_id)
    }

    /// Return active plugin dependency edges `(dependent_id, provider_id)`.
    pub fn dependency_edges(&self) -> Vec<(String, String)> {
        self.plugins.dependency_edges()
    }

    /// Mount a [`Plugin`] inside its own tracked [`Fiber`].
    ///
    /// - Validates every declared `inject` dependency (seam ID or plugin ID).
    /// - If `apply()` fails, rolls back every partial effect in LIFO order and
    ///   records the `Failed` state in [`PluginRegistry`].
    /// - On success, links the fiber to this context's [`EffectStack`] with
    ///   automatic handle unlinking when disposed individually.
    pub async fn mount<P: Plugin>(&self, plugin: P) -> RuntimeResult<Fiber> {
        self.mount_dyn(&plugin).await
    }

    /// Mount a dynamically boxed [`Plugin`] inside its own tracked [`Fiber`].
    pub async fn mount_boxed(&self, plugin: Box<dyn Plugin>) -> RuntimeResult<Fiber> {
        self.mount_dyn(plugin.as_ref()).await
    }

    async fn mount_dyn(&self, plugin: &dyn Plugin) -> RuntimeResult<Fiber> {
        let metadata = plugin.metadata();
        let plugin_id = metadata.id.clone();
        let plugin_name = metadata.name.clone();

        if self
            .plugins
            .begin_mount(metadata.clone(), self.scope.label.clone())
            .is_err()
        {
            return Err(RuntimeError::DuplicatePlugin { plugin: plugin_id });
        }

        // Verify all declared `inject` dependencies before invoking `apply`.
        for dep in &metadata.inject {
            let satisfied = if dep.starts_with("seam.") {
                self.has_seam(dep)
            } else {
                self.plugins.has_capability(dep) || self.has_seam(dep)
            };
            if !satisfied {
                let reason = format!("missing required dependency '{dep}'");
                self.plugins.mark_failed(&plugin_id, reason);
                return Err(RuntimeError::MissingDependency {
                    plugin: plugin_id,
                    dependency: dep.clone(),
                });
            }
        }

        let fiber_effects = EffectStack::new();
        let provided_recorder = Arc::new(Mutex::new(Vec::new()));
        let fiber_ctx = Self {
            scope: Arc::clone(&self.scope),
            effects: fiber_effects.clone(),
            settings: self.settings.clone(),
            plugins: self.plugins.clone(),
            topology: self.topology.clone(),
            provided_seams_recorder: Some(Arc::clone(&provided_recorder)),
        };

        if let Err(err) = plugin.apply(&fiber_ctx).await {
            fiber_effects.dispose().await;
            let reason = err.to_string();
            self.plugins.mark_failed(&plugin_id, reason.clone());
            return Err(RuntimeError::PluginMountFailed {
                plugin: plugin_id,
                reason,
            });
        }

        let provided_seams = provided_recorder
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        self.plugins
            .mark_active(&plugin_id, provided_seams, fiber_effects.clone());

        let parent_cleanup = fiber_effects.clone();
        let cleanup_id = plugin_id.clone();
        let cleanup_registry = self.plugins.clone();
        let parent_handle = self.effects.push_async(move || async move {
            let _ = cleanup_registry.mark_unloading(&cleanup_id);
            parent_cleanup.dispose().await;
            cleanup_registry.mark_disposed(&cleanup_id);
        });
        fiber_effects.push_sync(move || {
            parent_handle.unlink();
        });

        Ok(Fiber {
            id: plugin_id,
            name: plugin_name,
            effects: fiber_effects,
            registry: self.plugins.clone(),
        })
    }

    /// Unload a mounted plugin and all active plugins that depend on it in strict
    /// reverse-topological order (dependents first, target last).
    pub async fn unload_plugin(&self, plugin_id: &str) -> RuntimeResult<Vec<String>> {
        self.unload_plugin_checked(plugin_id, true).await
    }

    /// Unload a mounted plugin with explicit dependency-graph control:
    /// - When `cascade == false`, returns [`RuntimeError::ActiveDependents`] if any active
    ///   plugin depends on `plugin_id`.
    /// - When `cascade == true`, tears down transitive dependents first in reverse-topological order.
    pub async fn unload_plugin_checked(
        &self,
        plugin_id: &str,
        cascade: bool,
    ) -> RuntimeResult<Vec<String>> {
        let Some(info) = self.plugins.get(plugin_id) else {
            return Err(RuntimeError::PluginNotFound {
                plugin: plugin_id.to_string(),
            });
        };
        if info.state != FiberState::Active {
            return Ok(Vec::new());
        }

        if !cascade {
            let dependents = self.plugins.direct_dependents(plugin_id);
            if !dependents.is_empty() {
                return Err(RuntimeError::ActiveDependents {
                    plugin: plugin_id.to_string(),
                    dependents,
                });
            }
        }

        let order = self.plugins.teardown_order(plugin_id);
        let mut unloaded = Vec::with_capacity(order.len());
        for id in order {
            if let Some(effects) = self.plugins.mark_unloading(&id) {
                effects.dispose().await;
                self.plugins.mark_disposed(&id);
                unloaded.push(id);
            }
        }
        Ok(unloaded)
    }

    /// Dispose this context and all mounted fibers/child scopes in LIFO order.
    pub async fn dispose(&self) {
        self.effects.dispose().await;
    }
}

/// Runtime module mounted into a [`Context`].
#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata::simple(self.name())
    }

    async fn apply(&self, ctx: &Context) -> RuntimeResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::PluginRuntimeKind;

    struct GreetingSeam;
    impl SeamKey for GreetingSeam {
        const ID: &'static str = "seam.test_greeting";
        type Service = String;
    }

    struct FailingPlugin;
    #[async_trait]
    impl Plugin for FailingPlugin {
        fn name(&self) -> &str {
            "failing-plugin"
        }
        async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
            ctx.provide::<GreetingSeam>(Arc::new("partial".into()))?;
            Err(RuntimeError::Other("boom".into()))
        }
    }

    struct GoodPlugin(&'static str);
    #[async_trait]
    impl Plugin for GoodPlugin {
        fn name(&self) -> &str {
            "good-plugin"
        }
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new(
                "good-plugin",
                "Good Plugin",
                "Provides greeting",
                PluginRuntimeKind::NativeModule,
            )
            .with_provides([GreetingSeam::ID])
        }
        async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
            ctx.provide::<GreetingSeam>(Arc::new(self.0.into()))
        }
    }

    struct ConsumerPlugin;
    #[async_trait]
    impl Plugin for ConsumerPlugin {
        fn name(&self) -> &str {
            "consumer-plugin"
        }
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new(
                "consumer-plugin",
                "Consumer Plugin",
                "Consumes greeting",
                PluginRuntimeKind::NativeModule,
            )
            .with_inject([GreetingSeam::ID])
        }
        async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
            let _ = ctx.require::<GreetingSeam>()?;
            Ok(())
        }
    }

    #[test]
    fn scope_isolation_and_plugin_rollback_work_deterministically() {
        futures::executor::block_on(async {
            let root = Context::root("root");
            // Mounting a failing plugin rolls back its partial seam registration.
            assert!(root.mount(FailingPlugin).await.is_err());
            assert!(root.get::<GreetingSeam>().is_none());
            assert_eq!(
                root.fiber_info("failing-plugin").unwrap().state,
                FiberState::Failed
            );

            // Consumer cannot mount before provider.
            assert!(matches!(
                root.mount(ConsumerPlugin).await,
                Err(RuntimeError::MissingDependency { .. })
            ));

            let fiber = root.mount(GoodPlugin("hello")).await.unwrap();
            assert_eq!(root.require::<GreetingSeam>().unwrap().as_str(), "hello");
            assert_eq!(fiber.state(), FiberState::Active);

            // Consumer now mounts cleanly.
            let _consumer = root.mount(ConsumerPlugin).await.unwrap();
            assert_eq!(
                root.dependency_edges(),
                vec![("consumer-plugin".to_string(), "good-plugin".to_string())]
            );

            // Non-cascading unload rejects while active dependents exist (zero privileged flag!).
            assert!(matches!(
                root.unload_plugin_checked("good-plugin", false).await,
                Err(RuntimeError::ActiveDependents { .. })
            ));

            // Child scope isolation and zero parent leak when child disposes early.
            let parent_fx_before = root.effects().len();
            let child = root.child_scope("session:1");
            assert_eq!(root.effects().len(), parent_fx_before + 1);
            assert_eq!(child.require::<GreetingSeam>().unwrap().as_str(), "hello");
            child
                .override_seam::<GreetingSeam>(Arc::new("child-hello".into()))
                .unwrap();
            assert_eq!(
                child.require::<GreetingSeam>().unwrap().as_str(),
                "child-hello"
            );
            assert_eq!(root.require::<GreetingSeam>().unwrap().as_str(), "hello");

            child.dispose().await;
            assert_eq!(root.effects().len(), parent_fx_before);
            assert_eq!(child.require::<GreetingSeam>().unwrap().as_str(), "hello");

            // Cascading unload tears down consumer first, then provider!
            let unloaded = root.unload_plugin("good-plugin").await.unwrap();
            assert_eq!(unloaded, vec!["consumer-plugin", "good-plugin"]);
            assert!(root.get::<GreetingSeam>().is_none());
            assert_eq!(
                root.fiber_info("consumer-plugin").unwrap().state,
                FiberState::Disposed
            );
            assert_eq!(
                root.fiber_info("good-plugin").unwrap().state,
                FiberState::Disposed
            );
        });
    }

    #[test]
    fn out_of_order_override_disposal_stays_isolated() {
        futures::executor::block_on(async {
            let root = Context::root("root");
            let c1 = root.child_scope("c1");
            let c2 = root.child_scope("c2");

            root.provide::<GreetingSeam>(Arc::new("base".into()))
                .unwrap();

            c1.override_seam::<GreetingSeam>(Arc::new("o1".into()))
                .unwrap();
            c2.override_seam::<GreetingSeam>(Arc::new("o2".into()))
                .unwrap();
            c1.dispose().await;
            assert_eq!(c2.require::<GreetingSeam>().unwrap().as_str(), "o2");
            c2.dispose().await;
            assert_eq!(root.require::<GreetingSeam>().unwrap().as_str(), "base");
        });
    }
}
