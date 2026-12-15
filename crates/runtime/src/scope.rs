//! Host-owned registries indexed by the full, authenticated scope path.

use std::collections::BTreeMap;

pub use agistack_plugin_abi::ScopePath;

/// Each layer owns its registrations. Locking is provided by the owning registry
/// so resolving and pinning a provider can share a single critical section.
#[derive(Debug, Default, Clone)]
pub struct ScopedLayers<T>(BTreeMap<ScopePath, T>);

impl<T> ScopedLayers<T> {
    pub fn get(&self, scope: &ScopePath) -> Option<&T> {
        self.0.get(scope)
    }

    pub fn get_mut(&mut self, scope: &ScopePath) -> Option<&mut T> {
        self.0.get_mut(scope)
    }

    pub fn get_or_default(&mut self, scope: &ScopePath) -> &mut T
    where
        T: Default,
    {
        self.0.entry(scope.clone()).or_default()
    }

    pub fn remove(&mut self, scope: &ScopePath) -> Option<T> {
        self.0.remove(scope)
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.0.values()
    }
}
