//! Scope-local namespaces, separate from the persistent user/tenant overlays.
use super::*;
use crate::{RuntimeError, RuntimeResult, ScopePath};

impl SettingsEntry {
    pub(crate) fn resolve(&self, ctx: &SettingsLookupContext) -> Option<Value> {
        let overrides = self.scoped_overrides.read().ok()?;
        Some(apply_scoped_layers(&self.cell.get(), &overrides, ctx))
    }
}

impl SettingsRegistry {
    /// Reserve a unique child scope until all of its fibers have been disposed.
    pub(crate) fn fork(&self, scope: ScopePath, effects: &EffectStack) -> RuntimeResult<Self> {
        let mut layers = self
            .layers
            .write()
            .map_err(|_| RuntimeError::Other("settings scope lock poisoned".into()))?;
        if layers.get(&scope).is_some() {
            return Err(RuntimeError::Other("scope already open".into()));
        }
        let entries = Arc::clone(layers.get_or_default(&scope));
        drop(layers);
        let index = Arc::clone(&self.layers);
        effects.push_sync(move || {
            if let Ok(mut guard) = index.write() {
                guard.remove(&scope);
            }
        });
        Ok(Self {
            entries,
            layers: Arc::clone(&self.layers),
            root: Arc::clone(&self.root),
        })
    }

    pub(crate) fn owns_cell(&self, namespace: &str, owner: &Arc<Volatile<Value>>) -> bool {
        self.entries.read().is_ok_and(|g| {
            g.get(namespace)
                .is_some_and(|entry| Arc::ptr_eq(&entry.cell, owner))
        })
    }

    /// Match the caller's cell under the same lock used to select the
    /// overlay map, even if this namespace was just rebound to a new row.
    pub(crate) fn resolve_bound(
        &self,
        namespace: &str,
        ctx: &SettingsLookupContext,
        owner: &Arc<Volatile<Value>>,
    ) -> Option<Value> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(namespace)?;
        if !Arc::ptr_eq(&entry.cell, owner) {
            return None;
        }
        entry.resolve(ctx)
    }

    /// Host-only lookup. A more specific live namespace shadows the entire
    /// parent cell. Never copy credentials or defaults between instances.
    pub fn resolve_in(&self, namespace: &str, scope: &ScopePath) -> Option<Value> {
        scope.validate().ok()?;
        let ctx = SettingsLookupContext {
            tenant_id: scope.tenant_id().map(str::to_owned),
            workspace_id: scope.workspace_id().map(str::to_owned),
            user_id: None,
        };
        let layers = self.layers.read().ok()?;
        for path in scope.ancestors() {
            let entries = if path == ScopePath::Global {
                &self.root
            } else if let Some(entries) = layers.get(&path) {
                entries
            } else {
                continue;
            };
            let live = entries.read().ok()?;
            if let Some(entry) = live.get(namespace) {
                let overrides = entry.scoped_overrides.read().ok()?;
                return Some(apply_scoped_layers(&entry.cell.get(), &overrides, &ctx));
            }
        }
        None
    }
}

impl Default for SettingsRegistry {
    fn default() -> Self {
        let root = Entries::default();
        Self {
            entries: Arc::clone(&root),
            root,
            layers: Default::default(),
        }
    }
}
