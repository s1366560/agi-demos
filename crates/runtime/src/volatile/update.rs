//! Validate and commit settings while retaining the selected instance's cell.
use super::*;

type SettingsWrite<'a> = crate::registry::Write<'a, BTreeMap<String, SettingsEntry>>;

impl SettingsRegistry {
    /// Draft and active tables initially share each row's cell. An affected
    /// cell is read-only until rollback or publication, even from within the
    /// draft. Only its newly registered replacement may receive staged writes.
    pub(super) fn writable(&self, namespace: &str) -> Result<SettingsWrite<'_>, String> {
        let guard = self
            .entries
            .write()
            .map_err(|_| "settings registry poisoned")?;
        let original = namespace
            .strip_prefix("plugin:")
            .and_then(|row| guard.original_for(row))
            .and_then(|active| active.get(namespace));
        if let (Some(old), Some(current)) = (original, guard.get(namespace)) {
            if Arc::ptr_eq(&old.cell, &current.cell) {
                return Err(format!(
                    "settings revision conflict for '{namespace}': lifecycle change pending"
                ));
            }
        }
        Ok(guard)
    }

    /// Update a namespace with optional optimistic concurrency check (`expected_revision`).
    /// Returns the new revision number on success.
    pub fn update_checked(
        &self,
        namespace: &str,
        value: Value,
        expected_revision: Option<u64>,
    ) -> Result<u64, String> {
        self.update_bound(namespace, value, expected_revision, None)
    }

    pub(crate) fn update_bound(
        &self,
        namespace: &str,
        value: Value,
        expected_revision: Option<u64>,
        owner: Option<&Arc<Volatile<Value>>>,
    ) -> Result<u64, String> {
        let (schema, cell, revision, validators) = {
            let guard = self.writable(namespace)?;
            let entry = guard
                .get(namespace)
                .ok_or_else(|| format!("unknown settings namespace: {namespace}"))?;
            if owner.is_some_and(|cell| !Arc::ptr_eq(&entry.cell, cell)) {
                return Err("settings instance has been replaced".into());
            }
            let snapshot_validators: Vec<PreCommitValidator> = entry
                .validators
                .read()
                .map(|v| v.iter().map(|(_, f)| Arc::clone(f)).collect())
                .unwrap_or_default();
            (
                entry.spec.json_schema.clone(),
                Arc::clone(&entry.cell),
                Arc::clone(&entry.revision),
                snapshot_validators,
            )
        };

        validate_json_schema(&schema, &value, "$")?;
        for validator in validators {
            validator(&value)?;
        }

        // Keep the revision and value indivisible to registry snapshots. The
        // validator may have unmounted and rebound this namespace.
        let guard = self.writable(namespace)?;
        if !guard
            .get(namespace)
            .is_some_and(|e| Arc::ptr_eq(&e.cell, &cell))
        {
            return Err("settings instance has been replaced".into());
        }
        let new_rev = if let Some(expected) = expected_revision {
            match revision.compare_exchange(
                expected,
                expected.saturating_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => expected.saturating_add(1),
                Err(actual) => {
                    return Err(format!(
                        "settings revision conflict for '{namespace}': expected {expected}, actual {actual}"
                    ));
                }
            }
        } else {
            revision.fetch_add(1, Ordering::AcqRel).saturating_add(1)
        };

        let next = Arc::new(value);
        let previous = cell.value.swap(Arc::clone(&next));
        drop(guard);
        cell.notify(&previous, &next);
        Ok(new_rev)
    }
}
