//! Microkernel plugin metadata, fiber lifecycle state machine, and dependency-aware
//! [`PluginRegistry`] inside `agistack-runtime` (pure wasm32-clean).
//!
//! Zero-privilege invariant: there is NO `protected` flag and NO privileged
//! `Core` / `Bundle` tier. Unload safety is governed strictly by the active
//! dependency graph.

use crate::registry::Registry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::effect::EffectStack;
use crate::manifest::PluginRuntimeKind;

/// Lifecycle state of a mounted plugin [`Fiber`](crate::Fiber).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiberState {
    Pending,
    Loading,
    Active,
    Failed,
    Unloading,
    Disposed,
}

/// Runtime metadata describing a mounted plugin fiber and its capability contracts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub kind: PluginRuntimeKind,
    /// Logical capabilities, tools, or event contracts provided by this plugin.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Required plugin IDs, capabilities, or event topics that must be active before mount.
    #[serde(default)]
    pub inject: Vec<String>,
    /// Isolated settings namespace owned by this plugin (`plugin:{id}`).
    #[serde(default)]
    pub config_namespace: Option<String>,
}

impl PluginMetadata {
    pub fn simple(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: String::new(),
            kind: PluginRuntimeKind::NativeModule,
            provides: Vec::new(),
            inject: Vec::new(),
            config_namespace: None,
        }
    }

    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        kind: PluginRuntimeKind,
    ) -> Self {
        let id = id.into();
        Self {
            config_namespace: Some(format!("plugin:{id}")),
            id,
            name: name.into(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: description.into(),
            kind,
            provides: Vec::new(),
            inject: Vec::new(),
        }
    }

    pub fn with_provides(mut self, items: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.provides = items.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_inject(mut self, items: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.inject = items.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_config_namespace(mut self, ns: impl Into<String>) -> Self {
        self.config_namespace = Some(ns.into());
        self
    }
}

/// Serializable inspection snapshot of a mounted or failed plugin fiber.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiberInfo {
    pub id: String,
    pub metadata: PluginMetadata,
    pub state: FiberState,
    pub scope_label: String,
    pub provided_capabilities: Vec<String>,
    pub required_capabilities: Vec<String>,
    pub effect_count: usize,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct RegisteredFiber {
    pub metadata: PluginMetadata,
    pub state: FiberState,
    pub scope_label: String,
    pub effects: Option<EffectStack>,
    pub last_error: Option<String>,
    pub mount_seq: u64,
    activation: u64,
}

impl RegisteredFiber {
    pub(crate) fn to_info(&self) -> FiberInfo {
        FiberInfo {
            id: self.metadata.id.clone(),
            metadata: self.metadata.clone(),
            state: self.state,
            scope_label: self.scope_label.clone(),
            provided_capabilities: self.metadata.provides.clone(),
            required_capabilities: self.metadata.inject.clone(),
            effect_count: self.effects.as_ref().map(EffectStack::len).unwrap_or(0),
            last_error: self.last_error.clone(),
        }
    }
}

/// Shared inventory of all plugin fibers mounted on a [`Context`](crate::Context) tree.
#[derive(Clone, Default)]
pub struct PluginRegistry {
    pub(crate) inner: Arc<Registry<PluginRegistryInner>>,
}

impl std::fmt::Debug for PluginRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.inner.read().map(|g| g.fibers.len()).unwrap_or(0);
        f.debug_struct("PluginRegistry")
            .field("fibers", &count)
            .finish()
    }
}

#[derive(Default, Clone)]
pub(crate) struct PluginRegistryInner {
    next_seq: u64,
    fibers: BTreeMap<String, RegisteredFiber>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin_mount(
        &self,
        metadata: PluginMetadata,
        scope_label: String,
    ) -> Result<(), String> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| "plugin registry lock poisoned".to_string())?;
        if let Some(existing) = guard.fibers.get(&metadata.id) {
            if matches!(
                existing.state,
                FiberState::Pending
                    | FiberState::Loading
                    | FiberState::Active
                    | FiberState::Unloading
            ) {
                return Err(format!("plugin '{}' is already mounted", metadata.id));
            }
        }
        guard.next_seq = guard.next_seq.saturating_add(1);
        let seq = guard.next_seq;
        let id = metadata.id.clone();
        guard.fibers.insert(
            id,
            RegisteredFiber {
                metadata,
                state: FiberState::Loading,
                scope_label,
                effects: None,
                last_error: None,
                mount_seq: seq,
                activation: {
                    // Draft mount_seq can be reused on rollback. Resource
                    // ownership must remain unique across discarded drafts.
                    static NEXT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(1);
                    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                },
            },
        );
        Ok(())
    }

    pub(crate) fn attach_effects(&self, id: &str, effects: &EffectStack) {
        if let Ok(mut registry) = self.inner.write() {
            if let Some(loading) = registry
                .fibers
                .get_mut(id)
                .filter(|f| f.state == FiberState::Loading)
            {
                loading.effects = Some(effects.clone());
            }
        }
    }

    pub(crate) fn has_replacement(&self, id: &str, original: &EffectStack) -> bool {
        self.inner.committed().fibers.get(id).is_some_and(|fiber| {
            fiber.state == FiberState::Active
                && fiber
                    .effects
                    .as_ref()
                    .is_some_and(|live| !live.same_stack(original))
        })
    }

    pub(crate) fn committed_activation(&self, id: &str) -> Option<u64> {
        self.inner.committed().fibers.get(id).map(|f| f.activation)
    }

    pub(crate) fn activation(&self, id: &str) -> Option<(u64, EffectStack)> {
        let guard = self.inner.read().ok()?;
        let fiber = guard.fibers.get(id)?;
        if fiber.state != FiberState::Active
            && !(fiber.state == FiberState::Loading && crate::registry::in_lifecycle_view())
        {
            return None;
        }
        Some((fiber.activation, fiber.effects.clone()?))
    }

    pub(crate) fn mark_active(&self, plugin_id: &str, effects: EffectStack) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(entry) = guard.fibers.get_mut(plugin_id) {
                entry.state = FiberState::Active;
                entry.effects = Some(effects);
                entry.last_error = None;
            }
        }
    }

    pub(crate) fn mark_failed(&self, plugin_id: &str, error: String) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(entry) = guard.fibers.get_mut(plugin_id) {
                entry.state = FiberState::Failed;
                entry.effects = None;
                entry.last_error = Some(error);
            }
        }
    }

    pub(crate) fn mark_unloading(
        &self,
        plugin_id: &str,
        owner: Option<&EffectStack>,
    ) -> Option<EffectStack> {
        let mut guard = self.inner.write().ok()?;
        let entry = guard.fibers.get_mut(plugin_id)?;
        if owner.is_some_and(|expected| {
            !entry
                .effects
                .as_ref()
                .is_some_and(|current| current.same_stack(expected))
        }) || matches!(entry.state, FiberState::Disposed | FiberState::Failed)
        {
            return None;
        }
        entry.state = FiberState::Unloading;
        entry.effects.clone()
    }

    pub(crate) fn mark_disposed(&self, plugin_id: &str, owner: &EffectStack) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(entry) = guard.fibers.get_mut(plugin_id).filter(|entry| {
                entry
                    .effects
                    .as_ref()
                    .is_some_and(|current| current.same_stack(owner))
            }) {
                entry.state = FiberState::Disposed;
                entry.effects = None;
            }
        }
    }

    /// Reset a `Failed` fiber cleanly back to `Disposed` (clearing `last_error`),
    /// leaving `Active` or other states untouched.
    pub fn mark_disposed_if_failed(&self, plugin_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(entry) = guard.fibers.get_mut(plugin_id) {
                if entry.state == FiberState::Failed {
                    entry.state = FiberState::Disposed;
                    entry.effects = None;
                    entry.last_error = None;
                }
            }
        }
    }

    /// Stable for the lifetime of this activation only. Reusing a row id
    /// after an unload must not revive its open transports.
    pub fn active_generation(&self, plugin_id: &str) -> Option<u64> {
        let guard = self.inner.read().ok()?;
        guard
            .fibers
            .get(plugin_id)
            .filter(|f| f.state == FiberState::Active)
            .map(|f| f.mount_seq)
    }

    pub fn is_active(&self, plugin_id: &str) -> bool {
        self.inner
            .read()
            .ok()
            .and_then(|g| {
                g.fibers
                    .get(plugin_id)
                    .map(|e| e.state == FiberState::Active)
            })
            .unwrap_or(false)
    }

    pub fn has_capability(&self, capability: &str) -> bool {
        let Ok(guard) = self.inner.read() else {
            return false;
        };
        guard.fibers.values().any(|f| {
            f.state == FiberState::Active
                && (f.metadata.id == capability
                    || f.metadata.provides.iter().any(|p| p == capability))
        })
    }

    /// Return all unique capabilities (`provides`) declared by active plugins.
    pub fn active_capabilities(&self) -> Vec<String> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut caps = BTreeSet::new();
        for fiber in guard.fibers.values() {
            if fiber.state == FiberState::Active {
                for cap in &fiber.metadata.provides {
                    caps.insert(cap.clone());
                }
            }
        }
        caps.into_iter().collect()
    }

    /// Return all active plugin IDs providing `capability` (or matching plugin ID),
    /// ordered deterministically by mount sequence.
    pub fn providers_for_capability(&self, capability: &str) -> Vec<String> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut providers: Vec<(&str, u64)> = guard
            .fibers
            .values()
            .filter(|f| {
                f.state == FiberState::Active
                    && (f.metadata.id == capability
                        || f.metadata.provides.iter().any(|p| p == capability))
            })
            .map(|f| (f.metadata.id.as_str(), f.mount_seq))
            .collect();
        providers.sort_by_key(|(_, seq)| *seq);
        providers.into_iter().map(|(id, _)| id.to_owned()).collect()
    }

    /// Return the primary (earliest-mounted active) provider plugin ID for `capability`.
    pub fn primary_provider_for(&self, capability: &str) -> Option<String> {
        self.providers_for_capability(capability).into_iter().next()
    }

    /// Return `true` when `plugin_id` is an active provider of `capability`.
    pub fn is_capability_provider(&self, plugin_id: &str, capability: &str) -> bool {
        let Ok(guard) = self.inner.read() else {
            return false;
        };
        guard.fibers.get(plugin_id).is_some_and(|f| {
            f.state == FiberState::Active
                && (f.metadata.id == capability
                    || f.metadata.provides.iter().any(|p| p == capability))
        })
    }

    /// Return `(plugin_id, version)` pairs for all active providers matching `target`.
    pub fn provider_versions(&self, target: &str) -> Vec<(String, String)> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .fibers
            .values()
            .filter(|f| {
                f.state == FiberState::Active
                    && (f.metadata.id == target || f.metadata.provides.iter().any(|p| p == target))
            })
            .map(|f| (f.metadata.id.clone(), f.metadata.version.clone()))
            .collect()
    }

    /// Return a typed capability resolution view over this plugin registry.
    pub fn capability_registry(&self) -> CapabilityRegistry {
        CapabilityRegistry {
            plugins: self.clone(),
        }
    }

    pub fn get(&self, plugin_id: &str) -> Option<FiberInfo> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.fibers.get(plugin_id).map(RegisteredFiber::to_info))
    }

    /// Snapshot all tracked fibers ordered by mount sequence.
    pub fn list(&self) -> Vec<FiberInfo> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut items: Vec<(&RegisteredFiber, u64)> =
            guard.fibers.values().map(|f| (f, f.mount_seq)).collect();
        items.sort_by_key(|(_, seq)| *seq);
        items.into_iter().map(|(f, _)| f.to_info()).collect()
    }

    /// Compute directed dependency edges `(dependent_plugin_id, provider_plugin_id)`.
    ///
    /// For logical capability edges (`capability:*`), an active dependent is only
    /// coupled to a provider when that provider is the SOLE remaining active provider
    /// of the capability (multi-provider failover allows unloading one provider safely).
    pub fn dependency_edges(&self) -> Vec<(String, String)> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut cap_providers: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, fiber) in &guard.fibers {
            if fiber.state != FiberState::Active {
                continue;
            }
            for cap in &fiber.metadata.provides {
                cap_providers
                    .entry(cap.clone())
                    .or_default()
                    .push(id.clone());
            }
        }

        let mut edges = BTreeSet::new();
        for (id, fiber) in &guard.fibers {
            if fiber.state != FiberState::Active {
                continue;
            }
            for dep in &fiber.metadata.inject {
                if guard
                    .fibers
                    .get(dep)
                    .is_some_and(|target| target.state == FiberState::Active)
                    && dep != id
                {
                    edges.insert((id.clone(), dep.clone()));
                }
                if let Some(providers) = cap_providers.get(dep) {
                    let external: Vec<&String> = providers
                        .iter()
                        .filter(|p| p.as_str() != id.as_str())
                        .collect();
                    if external.len() == 1 {
                        edges.insert((id.clone(), external[0].clone()));
                    }
                }
            }
        }
        edges.into_iter().collect()
    }

    /// Return direct active dependents that require `target_id`.
    pub fn direct_dependents(&self, target_id: &str) -> Vec<String> {
        self.dependency_edges()
            .into_iter()
            .filter(|(_, provider)| provider == target_id)
            .map(|(dependent, _)| dependent)
            .collect()
    }

    /// Compute reverse-topological teardown order for unloading `target_id`:
    /// transitive dependents appear strictly BEFORE the plugin they depend on.
    pub fn teardown_order(&self, target_id: &str) -> Vec<String> {
        let edges = self.dependency_edges();
        let mut dependents_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (dependent, provider) in edges {
            dependents_map.entry(provider).or_default().push(dependent);
        }

        let mut visited = BTreeSet::new();
        let mut order = Vec::new();
        fn dfs(
            node: &str,
            dependents_map: &BTreeMap<String, Vec<String>>,
            visited: &mut BTreeSet<String>,
            order: &mut Vec<String>,
        ) {
            if !visited.insert(node.to_string()) {
                return;
            }
            if let Some(deps) = dependents_map.get(node) {
                for dep in deps {
                    dfs(dep, dependents_map, visited, order);
                }
            }
            order.push(node.to_string());
        }

        dfs(target_id, &dependents_map, &mut visited, &mut order);
        order
    }
}

/// Capability-based plugin provider resolution registry (decouples Host & plugins
/// from concrete plugin IDs).
#[derive(Clone, Debug)]
pub struct CapabilityRegistry {
    plugins: PluginRegistry,
}

impl CapabilityRegistry {
    pub fn has_capability(&self, capability: &str) -> bool {
        self.plugins.has_capability(capability)
    }

    pub fn providers_for_capability(&self, capability: &str) -> Vec<String> {
        self.plugins.providers_for_capability(capability)
    }

    pub fn primary_provider_for(&self, capability: &str) -> Option<String> {
        self.plugins.primary_provider_for(capability)
    }

    pub fn is_capability_provider(&self, plugin_id: &str, capability: &str) -> bool {
        self.plugins.is_capability_provider(plugin_id, capability)
    }

    pub fn active_capabilities(&self) -> Vec<String> {
        self.plugins.active_capabilities()
    }
}

/// Lightweight wasm32-clean SemVer range matcher supporting `^`, `~`, `>=`, `<=`,
/// `>`, `<`, `=`, `*`, space/comma AND clauses, and `||` OR clauses.
pub fn dependency_version_satisfies(version: &str, range: &str) -> bool {
    let Ok(ver) = parse_semver_tuple(version) else {
        return false;
    };
    let trimmed = range.trim();
    if trimmed.is_empty() || trimmed == "*" || trimmed.eq_ignore_ascii_case("latest") {
        return true;
    }
    trimmed.split("||").any(|or_clause| {
        let clause = or_clause.trim();
        !clause.is_empty()
            && clause
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|t| !t.is_empty())
                .all(|comp| match_semver_comparator(ver, comp))
    })
}

fn parse_semver_tuple(raw: &str) -> Result<(u64, u64, u64), ()> {
    let trimmed = raw.trim().trim_start_matches('v');
    let core = trimmed
        .split('+')
        .next()
        .unwrap_or(trimmed)
        .split('-')
        .next()
        .unwrap_or(trimmed);
    let mut parts = core.split('.');
    let major = parts.next().ok_or(())?.parse::<u64>().map_err(|_| ())?;
    let minor = match parts.next() {
        Some(s) => s.parse::<u64>().map_err(|_| ())?,
        None => 0,
    };
    let patch = match parts.next() {
        Some(s) => s.parse::<u64>().map_err(|_| ())?,
        None => 0,
    };
    if parts.next().is_some() {
        return Err(());
    }
    Ok((major, minor, patch))
}

fn match_semver_comparator(ver: (u64, u64, u64), comp: &str) -> bool {
    if comp == "*" || comp == "x" || comp == "X" {
        return true;
    }
    if let Some(rest) = comp.strip_prefix(">=") {
        return parse_semver_tuple(rest).is_ok_and(|b| ver >= b);
    }
    if let Some(rest) = comp.strip_prefix("<=") {
        return parse_semver_tuple(rest).is_ok_and(|b| ver <= b);
    }
    if let Some(rest) = comp.strip_prefix('>') {
        return parse_semver_tuple(rest).is_ok_and(|b| ver > b);
    }
    if let Some(rest) = comp.strip_prefix('<') {
        return parse_semver_tuple(rest).is_ok_and(|b| ver < b);
    }
    if let Some(rest) = comp.strip_prefix('^') {
        let Ok(base) = parse_semver_tuple(rest) else {
            return false;
        };
        let upper = if base.0 > 0 {
            (base.0 + 1, 0, 0)
        } else if base.1 > 0 {
            (0, base.1 + 1, 0)
        } else {
            (0, 0, base.2 + 1)
        };
        return ver >= base && ver < upper;
    }
    if let Some(rest) = comp.strip_prefix('~') {
        let Ok(base) = parse_semver_tuple(rest) else {
            return false;
        };
        let upper = (base.0, base.1 + 1, 0);
        return ver >= base && ver < upper;
    }
    let rest = comp.strip_prefix('=').unwrap_or(comp);
    parse_semver_tuple(rest).is_ok_and(|b| ver == b)
}
