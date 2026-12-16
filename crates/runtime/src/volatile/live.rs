//! Host rollback state for a single remounted namespace. Values may contain
//! secrets. No serialization, debug output, callbacks, or strong owner handles.
use std::sync::{atomic::AtomicBool, Weak};

use super::*;

const STALE: &str = "settings instance changed during recovery";
const POISONED: &str = "settings registry poisoned";

/// A single-use, in-memory snapshot for the host's lifecycle transaction.
pub struct LiveSettings {
    registry: Weak<crate::registry::Registry<BTreeMap<String, SettingsEntry>>>,
    source: Weak<Volatile<Value>>,
    spec: SettingsNamespaceSpec,
    raw: Arc<Value>,
    revision: u64,
    overrides: BTreeMap<SettingsScopeKey, Value>,
    restored: AtomicBool,
}

impl SettingsRegistry {
    /// Capture a consistent, unredacted settings revision for an impending unmount.
    pub fn snapshot_live(&self, namespace: &str) -> Result<Option<LiveSettings>, String> {
        let guard = self.entries.read().map_err(|_| POISONED)?;
        let Some(entry) = guard.get(namespace) else {
            return Ok(None);
        };
        let overrides = entry.scoped_overrides.read().map_err(|_| POISONED)?;
        Ok(Some(LiveSettings {
            registry: Arc::downgrade(&self.entries),
            source: Arc::downgrade(&entry.cell),
            spec: entry.spec.clone(),
            raw: entry.cell.get(),
            revision: entry.revision.load(Ordering::Acquire),
            overrides: overrides.clone(),
            restored: AtomicBool::new(false),
        }))
    }

    /// Restore only a fresh registration of this namespace in the same scope.
    /// The new instance supplies validators and subscribers. Neither runs while
    /// a registry, validator, or override lock is held.
    pub fn restore_live(&self, snapshot: &LiveSettings) -> Result<(), String> {
        if !snapshot.registry.ptr_eq(&Arc::downgrade(&self.entries))
            || snapshot.restored.load(Ordering::Acquire)
        {
            return Err(STALE.into());
        }
        let namespace = &snapshot.spec.namespace;
        let (cell, initial, validators) = {
            let guard = self.entries.read().map_err(|_| POISONED)?;
            let entry = guard.get(namespace).ok_or(STALE)?;
            if snapshot.source.ptr_eq(&Arc::downgrade(&entry.cell))
                || entry.spec != snapshot.spec
                || entry.revision.load(Ordering::Acquire) != 1
            {
                return Err(STALE.into());
            }
            let validators = entry.validators.read().map_err(|_| POISONED)?.clone();
            (Arc::clone(&entry.cell), entry.cell.get(), validators)
        };

        let validate = |value: &Value| -> Result<(), String> {
            validate_json_schema(&snapshot.spec.json_schema, value, "$")?;
            for (_, validator) in &validators {
                validator(value)?;
            }
            Ok(())
        };
        validate(&snapshot.raw)?;
        for key in snapshot.overrides.keys() {
            validate(&apply_scoped_layers(
                &snapshot.raw,
                &snapshot.overrides,
                &key.lookup_context(),
            ))?;
        }

        {
            let guard = self.writable(namespace)?;
            let entry = guard.get(namespace).ok_or(STALE)?;
            let current = entry.validators.read().map_err(|_| POISONED)?;
            let mut overrides = entry.scoped_overrides.write().map_err(|_| POISONED)?;
            if !Arc::ptr_eq(&entry.cell, &cell)
                || !Arc::ptr_eq(&entry.cell.get(), &initial)
                || entry.revision.load(Ordering::Acquire) != 1
                || !overrides.is_empty()
                || !current
                    .iter()
                    .map(|v| v.0)
                    .eq(validators.iter().map(|v| v.0))
                || snapshot.restored.swap(true, Ordering::AcqRel)
            {
                return Err(STALE.into());
            }
            *overrides = snapshot.overrides.clone();
            entry.revision.store(snapshot.revision, Ordering::Release);
            cell.value.store(Arc::clone(&snapshot.raw));
        }
        if initial != snapshot.raw {
            cell.notify(&initial, &snapshot.raw);
        }
        Ok(())
    }
}
