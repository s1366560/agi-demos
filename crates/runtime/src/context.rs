//! Event-driven zero-privilege `Context`, `Fiber`, and `Plugin` lifecycle (`wasm32-clean`).
//!
//! - Every plugin mounts into a tracked [`Fiber`] backed by a reversible [`EffectStack`].
//! - Dependencies are declared via [`PluginMetadata::inject`] and satisfied by active
//!   plugin IDs or declared capabilities in [`PluginMetadata::provides`].
//! - If `apply()` fails, every partial effect is unwound in LIFO order.
//! - `unload_plugin()` tears down active dependents first in reverse-topological order.

use std::sync::Arc;

use async_trait::async_trait;
use thiserror::Error;

use crate::effect::EffectStack;
use crate::plugin::{FiberInfo, FiberState, PluginMetadata, PluginRegistry};
use crate::volatile::{SettingsNamespaceSpec, SettingsRegistry, Volatile};

#[derive(Debug, Error)]
pub enum RuntimeError {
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
    /// In-process evidence from the native handler for this request only.
    #[error("runtime error: {0}")]
    ToolRejected(crate::event_bus::ToolRejection),
    #[error("runtime error: {0}")]
    Other(String),
}

pub type RuntimeResult<T> = Result<T, RuntimeError>;

/// Handle to a mounted plugin fiber. Disposing the fiber unwinds every
/// subscription, route, event handler, and settings cell in LIFO order.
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
        if self.effects.is_disposed() {
            return FiberState::Disposed;
        }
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
        let _ = self.registry.mark_unloading(&self.id, Some(&self.effects));
        self.effects.dispose().await;
        self.registry.mark_disposed(&self.id, &self.effects);
    }
}

/// Composable microkernel execution context carrying a shared [`SettingsRegistry`],
/// a shared [`PluginRegistry`], and the owning [`EffectStack`].
#[derive(Clone)]
pub struct Context {
    label: Arc<String>,
    effects: EffectStack,
    settings: SettingsRegistry,
    plugins: PluginRegistry,
}

impl Default for Context {
    fn default() -> Self {
        Self::root("root")
    }
}

impl Context {
    pub fn root(label: impl Into<String>) -> Self {
        Self::with_settings(label, SettingsRegistry::new(), EffectStack::new())
    }

    pub(crate) fn with_settings(
        label: impl Into<String>,
        settings: SettingsRegistry,
        effects: EffectStack,
    ) -> Self {
        Self {
            label: Arc::new(label.into()),
            effects,
            settings,
            plugins: PluginRegistry::new(),
        }
    }

    pub fn label(&self) -> &str {
        &self.label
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

    /// Return all unique capabilities (`provides`) declared by currently active plugins.
    pub fn active_capabilities(&self) -> Vec<String> {
        self.plugins.active_capabilities()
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
    /// - Validates every declared `inject` dependency (active plugin ID or capability).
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
            .begin_mount(metadata.clone(), (*self.label).clone())
            .is_err()
        {
            return Err(RuntimeError::DuplicatePlugin { plugin: plugin_id });
        }

        // Verify all declared `inject` dependencies before invoking `apply`.
        for dep in &metadata.inject {
            if !self.plugins.has_capability(dep) {
                let reason = format!("missing required dependency '{dep}'");
                self.plugins.mark_failed(&plugin_id, reason);
                return Err(RuntimeError::MissingDependency {
                    plugin: plugin_id,
                    dependency: dep.clone(),
                });
            }
        }

        let fiber_effects = EffectStack::for_plugin(&plugin_id);
        if let Some(draft) = self.plugins.inner.current() {
            draft.track(&fiber_effects);
        }
        let fiber_ctx = Self {
            label: Arc::clone(&self.label),
            effects: fiber_effects.clone(),
            settings: self.settings.clone(),
            plugins: self.plugins.clone(),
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

        self.plugins.mark_active(&plugin_id, fiber_effects.clone());

        let parent_cleanup = fiber_effects.clone();
        let cleanup_id = plugin_id.clone();
        let cleanup_registry = self.plugins.clone();
        let Some(parent_handle) = self.effects.try_push_async(move || async move {
            let _ = cleanup_registry.mark_unloading(&cleanup_id, Some(&parent_cleanup));
            parent_cleanup.dispose().await;
            cleanup_registry.mark_disposed(&cleanup_id, &parent_cleanup);
        }) else {
            fiber_effects.dispose().await;
            self.plugins.mark_disposed(&plugin_id, &fiber_effects);
            return Err(RuntimeError::Other(
                "context disposed while mounting".into(),
            ));
        };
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
            if let Some(effects) = self.plugins.mark_unloading(&id, None) {
                if !self
                    .plugins
                    .inner
                    .current()
                    .is_some_and(|draft| draft.retire(&effects))
                {
                    effects.dispose().await;
                }
                self.plugins.mark_disposed(&id, &effects);
                unloaded.push(id);
            }
        }
        Ok(unloaded)
    }

    /// Dispose this context and all mounted fibers in LIFO order.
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
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::manifest::PluginRuntimeKind;

    struct FailingPlugin(Arc<AtomicBool>);
    #[async_trait]
    impl Plugin for FailingPlugin {
        fn name(&self) -> &str {
            "failing-plugin"
        }
        async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
            let rolled_back = Arc::clone(&self.0);
            ctx.effects().push_sync(move || {
                rolled_back.store(true, Ordering::SeqCst);
            });
            Err(RuntimeError::Other("boom".into()))
        }
    }

    struct GoodPlugin;
    #[async_trait]
    impl Plugin for GoodPlugin {
        fn name(&self) -> &str {
            "good-plugin"
        }
        fn metadata(&self) -> PluginMetadata {
            PluginMetadata::new(
                "good-plugin",
                "Good Plugin",
                "Provides greeting capability",
                PluginRuntimeKind::NativeModule,
            )
            .with_provides(["capability:greeting"])
        }
        async fn apply(&self, _ctx: &Context) -> RuntimeResult<()> {
            Ok(())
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
                "Consumes greeting capability",
                PluginRuntimeKind::NativeModule,
            )
            .with_inject(["capability:greeting"])
        }
        async fn apply(&self, _ctx: &Context) -> RuntimeResult<()> {
            Ok(())
        }
    }

    #[test]
    fn capability_dependency_graph_and_rollback_work_deterministically() {
        futures::executor::block_on(async {
            let root = Context::root("root");
            let rolled_back = Arc::new(AtomicBool::new(false));
            assert!(root
                .mount(FailingPlugin(Arc::clone(&rolled_back)))
                .await
                .is_err());
            assert!(rolled_back.load(Ordering::SeqCst));
            assert_eq!(
                root.fiber_info("failing-plugin").unwrap().state,
                FiberState::Failed
            );

            // Consumer cannot mount before provider capability is active.
            assert!(matches!(
                root.mount(ConsumerPlugin).await,
                Err(RuntimeError::MissingDependency { .. })
            ));

            let fiber = root.mount(GoodPlugin).await.unwrap();
            assert_eq!(fiber.state(), FiberState::Active);
            assert_eq!(
                root.active_capabilities(),
                vec!["capability:greeting".to_string()]
            );

            // Consumer now mounts cleanly.
            let _consumer = root.mount(ConsumerPlugin).await.unwrap();
            assert_eq!(
                root.dependency_edges(),
                vec![("consumer-plugin".to_string(), "good-plugin".to_string())]
            );

            // Non-cascading unload rejects while active dependents exist.
            assert!(matches!(
                root.unload_plugin_checked("good-plugin", false).await,
                Err(RuntimeError::ActiveDependents { .. })
            ));

            // Cascading unload tears down consumer first, then provider.
            let unloaded = root.unload_plugin("good-plugin").await.unwrap();
            assert_eq!(unloaded, vec!["consumer-plugin", "good-plugin"]);
            assert!(root.active_capabilities().is_empty());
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
}
