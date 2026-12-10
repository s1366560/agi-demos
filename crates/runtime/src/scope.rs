//! Hierarchical scope keys, cycle-free scope topology, and generation-tagged
//! `ScopedLayers<K, V>` inspired by DeepSeek Harness `@dsh/scope`.
//!
//! Enables nearest-scope-wins overrides across `Global -> Workspace -> Preset -> Session`
//! while guaranteeing automatic cleanup on effect disposal without out-of-order
//! clobbering or empty-scope memory leaks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::context::{RuntimeError, RuntimeResult};
use crate::effect::{EffectHandle, EffectStack};

/// Canonical scope identifier in the AGI Stack runtime hierarchy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ScopeKey {
    Global,
    Workspace(String),
    Preset(String),
    Session(String),
    Custom(String),
}

impl ScopeKey {
    pub fn label(&self) -> String {
        match self {
            Self::Global => "global".to_string(),
            Self::Workspace(id) => format!("workspace:{id}"),
            Self::Preset(id) => format!("preset:{id}"),
            Self::Session(id) => format!("session:{id}"),
            Self::Custom(id) => format!("custom:{id}"),
        }
    }
}

/// Cycle-free parent-link graph among [`ScopeKey`] nodes.
///
/// Any scope without an explicit parent implicitly falls back to [`ScopeKey::Global`].
#[derive(Clone, Default)]
pub struct ScopeTopology {
    parents: Arc<RwLock<BTreeMap<ScopeKey, ScopeKey>>>,
}

impl std::fmt::Debug for ScopeTopology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let edges = self.parents.read().map(|g| g.len()).unwrap_or(0);
        f.debug_struct("ScopeTopology")
            .field("edges", &edges)
            .finish()
    }
}

impl ScopeTopology {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind `child` to `parent`, rejecting self-links and ancestry cycles.
    /// Automatically unbinds when `effects` is disposed.
    pub fn bind_parent(
        &self,
        child: ScopeKey,
        parent: ScopeKey,
        effects: &EffectStack,
    ) -> RuntimeResult<EffectHandle> {
        if child == ScopeKey::Global {
            return Err(RuntimeError::Other(
                "global scope cannot have a parent".into(),
            ));
        }
        if child == parent {
            return Err(RuntimeError::Other(format!(
                "scope cycle detected: {} cannot parent itself",
                child.label()
            )));
        }

        let mut guard = self
            .parents
            .write()
            .map_err(|_| RuntimeError::Other("scope topology lock poisoned".into()))?;

        // Walk upward from `parent` to verify `child` is not already an ancestor.
        let mut cursor = Some(parent.clone());
        let mut seen = BTreeSet::new();
        while let Some(node) = cursor {
            if node == child {
                return Err(RuntimeError::Other(format!(
                    "scope cycle detected binding {} -> {}",
                    child.label(),
                    parent.label()
                )));
            }
            if !seen.insert(node.clone()) {
                break;
            }
            cursor = guard.get(&node).cloned();
        }

        guard.insert(child.clone(), parent.clone());
        drop(guard);

        let parents = Arc::clone(&self.parents);
        let child_key = child;
        let expected_parent = parent;
        let handle = effects.push_sync(move || {
            if let Ok(mut g) = parents.write() {
                if g.get(&child_key) == Some(&expected_parent) {
                    g.remove(&child_key);
                }
            }
        });
        Ok(handle)
    }

    /// Return the direct parent of `scope`, if explicitly bound.
    pub fn parent_of(&self, scope: &ScopeKey) -> Option<ScopeKey> {
        self.parents.read().ok().and_then(|g| g.get(scope).cloned())
    }

    /// Return the lookup chain from `scope` upward, always terminating with
    /// [`ScopeKey::Global`].
    pub fn ancestry(&self, scope: &ScopeKey) -> Vec<ScopeKey> {
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let guard = self.parents.read().ok();
        let mut cursor = Some(scope.clone());
        while let Some(node) = cursor {
            if !seen.insert(node.clone()) {
                break;
            }
            let next = guard.as_ref().and_then(|g| g.get(&node).cloned());
            chain.push(node);
            cursor = next;
        }
        if !seen.contains(&ScopeKey::Global) {
            chain.push(ScopeKey::Global);
        }
        chain
    }
}

struct GenerationStack<V> {
    items: Vec<(u64, V)>,
}

type ScopeLayerMap<K, V> = BTreeMap<ScopeKey, BTreeMap<K, GenerationStack<V>>>;

/// Scoped key-value overlay registry with nearest-scope-wins resolution and
/// generation-tagged effect cleanup.
pub struct ScopedLayers<K, V> {
    next_gen: AtomicU64,
    layers: Arc<RwLock<ScopeLayerMap<K, V>>>,
}

impl<K: Ord + Clone + Send + Sync + 'static, V: Clone + Send + Sync + 'static> Default
    for ScopedLayers<K, V>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Ord + Clone + Send + Sync + 'static, V: Clone + Send + Sync + 'static> Clone
    for ScopedLayers<K, V>
{
    fn clone(&self) -> Self {
        Self {
            next_gen: AtomicU64::new(self.next_gen.load(Ordering::Relaxed)),
            layers: Arc::clone(&self.layers),
        }
    }
}

impl<K: Ord + Clone + Send + Sync + 'static, V: Clone + Send + Sync + 'static> ScopedLayers<K, V> {
    pub fn new() -> Self {
        Self {
            next_gen: AtomicU64::new(1),
            layers: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Register `value` at `(scope, key)` bound to `effects`.
    /// Disposing `effects` removes ONLY this exact generation entry and reclaims
    /// empty scope maps automatically.
    pub fn register(
        &self,
        scope: ScopeKey,
        key: K,
        value: V,
        effects: &EffectStack,
    ) -> EffectHandle {
        let gen_id = self.next_gen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.layers.write() {
            guard
                .entry(scope.clone())
                .or_default()
                .entry(key.clone())
                .or_insert_with(|| GenerationStack { items: Vec::new() })
                .items
                .push((gen_id, value));
        }
        let layers = Arc::clone(&self.layers);
        effects.push_sync(move || {
            if let Ok(mut guard) = layers.write() {
                if let Some(scope_map) = guard.get_mut(&scope) {
                    if let Some(stack) = scope_map.get_mut(&key) {
                        stack.items.retain(|(id, _)| *id != gen_id);
                        if stack.items.is_empty() {
                            scope_map.remove(&key);
                        }
                    }
                    if scope_map.is_empty() {
                        guard.remove(&scope);
                    }
                }
            }
        })
    }

    /// Resolve `key` for `scope` walking upward through `topology` (nearest scope wins).
    pub fn resolve(&self, scope: &ScopeKey, topology: &ScopeTopology, key: &K) -> Option<V> {
        let chain = topology.ancestry(scope);
        let guard = self.layers.read().ok()?;
        for candidate in &chain {
            if let Some(v) = guard
                .get(candidate)
                .and_then(|m| m.get(key))
                .and_then(|s| s.items.last())
                .map(|(_, val)| val.clone())
            {
                return Some(v);
            }
        }
        None
    }

    /// Collect merged key-value view visible from `scope` (closer scopes override ancestors).
    pub fn collect_merged(&self, scope: &ScopeKey, topology: &ScopeTopology) -> BTreeMap<K, V> {
        let chain = topology.ancestry(scope);
        let mut merged = BTreeMap::new();
        let Ok(guard) = self.layers.read() else {
            return merged;
        };
        for candidate in chain.iter().rev() {
            if let Some(scope_map) = guard.get(candidate) {
                for (k, stack) in scope_map {
                    if let Some((_, val)) = stack.items.last() {
                        merged.insert(k.clone(), val.clone());
                    }
                }
            }
        }
        merged
    }

    /// Number of currently live scope buckets (verifies empty scopes are reclaimed).
    pub fn scope_count(&self) -> usize {
        self.layers.read().map(|g| g.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_scope_wins_and_disposal_reclaims_empty_buckets() {
        let topology = ScopeTopology::new();
        let layers: ScopedLayers<String, String> = ScopedLayers::new();

        let root_fx = EffectStack::new();
        let ws_fx = EffectStack::new();
        let sess_fx = EffectStack::new();

        let ws = ScopeKey::Workspace("repo-a".into());
        let sess = ScopeKey::Session("s-1".into());

        topology
            .bind_parent(ws.clone(), ScopeKey::Global, &ws_fx)
            .unwrap();
        topology
            .bind_parent(sess.clone(), ws.clone(), &sess_fx)
            .unwrap();

        layers.register(
            ScopeKey::Global,
            "model".into(),
            "global-m".into(),
            &root_fx,
        );
        layers.register(ws.clone(), "model".into(), "ws-m".into(), &ws_fx);
        layers.register(sess.clone(), "model".into(), "sess-m".into(), &sess_fx);
        layers.register(ScopeKey::Global, "fallback".into(), "ok".into(), &root_fx);

        assert_eq!(
            layers.resolve(&sess, &topology, &"model".into()).as_deref(),
            Some("sess-m")
        );
        assert_eq!(
            layers
                .resolve(&sess, &topology, &"fallback".into())
                .as_deref(),
            Some("ok")
        );
        assert_eq!(layers.scope_count(), 3);

        // Disposing session falls back to workspace and reclaims the session bucket.
        futures::executor::block_on(sess_fx.dispose());
        assert_eq!(layers.scope_count(), 2);
        assert_eq!(
            layers.resolve(&sess, &topology, &"model".into()).as_deref(),
            Some("global-m")
        );
        assert_eq!(
            layers.resolve(&ws, &topology, &"model".into()).as_deref(),
            Some("ws-m")
        );
    }

    #[test]
    fn topology_rejects_cycles_and_out_of_order_override_disposal_preserves_newer() {
        let topology = ScopeTopology::new();
        let fx = EffectStack::new();
        let a = ScopeKey::Custom("a".into());
        let b = ScopeKey::Custom("b".into());

        topology.bind_parent(a.clone(), b.clone(), &fx).unwrap();
        assert!(topology.bind_parent(b.clone(), a.clone(), &fx).is_err());
        assert!(topology.bind_parent(a.clone(), a.clone(), &fx).is_err());

        let layers: ScopedLayers<&'static str, &'static str> = ScopedLayers::new();
        let fx1 = EffectStack::new();
        let fx2 = EffectStack::new();
        layers.register(ScopeKey::Global, "k", "first", &fx1);
        layers.register(ScopeKey::Global, "k", "second", &fx2);

        // Dispose first override out of order — second must remain active!
        futures::executor::block_on(fx1.dispose());
        assert_eq!(
            layers.resolve(&ScopeKey::Global, &topology, &"k"),
            Some("second")
        );

        futures::executor::block_on(fx2.dispose());
        assert_eq!(layers.resolve(&ScopeKey::Global, &topology, &"k"), None);
        assert_eq!(layers.scope_count(), 0);
    }
}
