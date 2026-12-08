//! Cordis-inspired `Context`, `Fiber`, `Scope`, and `Plugin` lifecycle.
//!
//! - Every capability seam is identified by a compile-time [`SeamKey`] binding
//!   an immutable string id to a concrete trait object `Arc<K::Service>`.
//! - `ctx.provide::<K>(service)` binds a real service into the active scope and
//!   automatically records a reversible disposer on the owning `Fiber`'s
//!   [`EffectStack`].
//! - `ctx.child_scope("session:123")` creates an isolated child context that
//!   inherits parent capabilities, can override seams locally without mutating
//!   the parent, and unwinds all child effects cleanly on `dispose()`.
//! - `ctx.mount(plugin)` mounts a [`Plugin`] inside a dedicated [`Fiber`]; if
//!   `apply` returns an error, every partially registered effect is rolled back
//!   automatically in LIFO order.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use thiserror::Error;

use crate::effect::EffectStack;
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
    #[error("plugin '{plugin}' failed to mount: {reason}")]
    PluginMountFailed { plugin: String, reason: String },
    #[error("runtime error: {0}")]
    Other(String),
}

pub type RuntimeResult<T> = Result<T, RuntimeError>;

struct StoredService {
    seam_id: &'static str,
    type_id: TypeId,
    value: Box<dyn Any + Send + Sync>,
}

struct ScopeNode {
    label: String,
    parent: Option<Arc<ScopeNode>>,
    services: RwLock<BTreeMap<&'static str, StoredService>>,
}

impl ScopeNode {
    fn new(label: impl Into<String>, parent: Option<Arc<ScopeNode>>) -> Arc<Self> {
        Arc::new(Self {
            label: label.into(),
            parent,
            services: RwLock::new(BTreeMap::new()),
        })
    }

    fn lookup<K: SeamKey>(&self) -> Option<Arc<K::Service>> {
        if let Ok(guard) = self.services.read() {
            if let Some(entry) = guard.get(K::ID) {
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
            for entry in guard.values() {
                if !out.contains(&entry.seam_id) {
                    out.push(entry.seam_id);
                }
            }
        }
    }
}

/// Handle to a mounted plugin or scoped runtime fiber. Disposing the fiber
/// unwinds every seam, hook, and subscription it registered in LIFO order.
#[derive(Clone, Debug)]
pub struct Fiber {
    name: String,
    effects: EffectStack,
}

impl Fiber {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn effects(&self) -> &EffectStack {
        &self.effects
    }

    pub async fn dispose(&self) {
        self.effects.dispose().await;
    }
}

/// Composable microkernel execution context carrying scoped Capability Seams,
/// a shared [`SettingsRegistry`], and the owning [`EffectStack`].
#[derive(Clone)]
pub struct Context {
    scope: Arc<ScopeNode>,
    effects: EffectStack,
    settings: SettingsRegistry,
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

    /// Create an isolated child scope that inherits all parent seams while
    /// keeping local overrides and cleanup effects strictly isolated.
    pub fn child_scope(&self, label: impl Into<String>) -> Self {
        let child_effects = EffectStack::new();
        let child = Self {
            scope: ScopeNode::new(label, Some(Arc::clone(&self.scope))),
            effects: child_effects.clone(),
            settings: self.settings.clone(),
        };
        // Disposing the parent also disposes any live child scopes.
        self.effects.push_async(move || async move {
            child_effects.dispose().await;
        });
        child
    }

    /// Provide a typed Capability Seam implementation in the current scope.
    /// Automatically unregisters on `effects.dispose()` unless superseded.
    pub fn provide<K: SeamKey>(&self, service: Arc<K::Service>) -> RuntimeResult<()> {
        let mut guard = self
            .scope
            .services
            .write()
            .map_err(|_| RuntimeError::Other("scope lock poisoned".into()))?;
        if guard.contains_key(K::ID) {
            return Err(RuntimeError::DuplicateSeam { seam: K::ID });
        }
        guard.insert(
            K::ID,
            StoredService {
                seam_id: K::ID,
                type_id: TypeId::of::<Arc<K::Service>>(),
                value: Box::new(service),
            },
        );
        drop(guard);

        let scope = Arc::clone(&self.scope);
        self.effects.push_sync(move || {
            if let Ok(mut guard) = scope.services.write() {
                guard.remove(K::ID);
            }
        });
        Ok(())
    }

    /// Override or replace a capability seam in the current scope (restoring any
    /// previous binding in this scope when disposed).
    pub fn override_seam<K: SeamKey>(&self, service: Arc<K::Service>) -> RuntimeResult<()> {
        let mut guard = self
            .scope
            .services
            .write()
            .map_err(|_| RuntimeError::Other("scope lock poisoned".into()))?;
        let previous = guard.insert(
            K::ID,
            StoredService {
                seam_id: K::ID,
                type_id: TypeId::of::<Arc<K::Service>>(),
                value: Box::new(service),
            },
        );
        drop(guard);

        let scope = Arc::clone(&self.scope);
        self.effects.push_sync(move || {
            if let Ok(mut guard) = scope.services.write() {
                match previous {
                    Some(prev) => {
                        guard.insert(K::ID, prev);
                    }
                    None => {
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

    /// Mount a [`Plugin`] inside its own [`Fiber`]. If `apply()` fails, every
    /// effect registered before the failure is rolled back automatically.
    pub async fn mount<P: Plugin>(&self, plugin: P) -> RuntimeResult<Fiber> {
        let name = plugin.name().to_string();
        let fiber_effects = EffectStack::new();
        let fiber_ctx = Self {
            scope: Arc::clone(&self.scope),
            effects: fiber_effects.clone(),
            settings: self.settings.clone(),
        };

        if let Err(err) = plugin.apply(&fiber_ctx).await {
            fiber_effects.dispose().await;
            return Err(RuntimeError::PluginMountFailed {
                plugin: name,
                reason: err.to_string(),
            });
        }

        let parent_cleanup = fiber_effects.clone();
        self.effects.push_async(move || async move {
            parent_cleanup.dispose().await;
        });

        Ok(Fiber {
            name,
            effects: fiber_effects,
        })
    }

    /// Dispose this context and all mounted fibers/child scopes in LIFO order.
    pub async fn dispose(&self) {
        self.effects.dispose().await;
    }
}

/// First-party or optional runtime module mounted into a [`Context`].
#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;
    async fn apply(&self, ctx: &Context) -> RuntimeResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct GreetingSeam;
    impl SeamKey for GreetingSeam {
        const ID: &'static str = "test.greeting";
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
        async fn apply(&self, ctx: &Context) -> RuntimeResult<()> {
            ctx.provide::<GreetingSeam>(Arc::new(self.0.into()))
        }
    }

    #[test]
    fn scope_isolation_and_plugin_rollback_work_deterministically() {
        futures::executor::block_on(async {
            let root = Context::root("root");
            // Mounting a failing plugin rolls back its partial seam registration.
            assert!(root.mount(FailingPlugin).await.is_err());
            assert!(root.get::<GreetingSeam>().is_none());

            let fiber = root.mount(GoodPlugin("hello")).await.unwrap();
            assert_eq!(root.require::<GreetingSeam>().unwrap().as_str(), "hello");

            let child = root.child_scope("session:1");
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
            assert_eq!(child.require::<GreetingSeam>().unwrap().as_str(), "hello");

            fiber.dispose().await;
            assert!(root.get::<GreetingSeam>().is_none());
        });
    }
}
