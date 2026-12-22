//! Pluggable multi-replica persistence backend for UI panel/session leases.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// Optional distributed persistence backend for multi-replica Cloud deployments
/// (e.g. PostgreSQL `client_ui_leases`).
pub trait UiLeaseBackend: Send + Sync {
    /// Load every persisted UI lease row keyed by `lease_id`.
    fn load_all(&self) -> Result<BTreeMap<String, Value>, String>;

    /// Atomically replace the persisted UI lease set for this profile/project.
    fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String>;
}

pub(crate) fn load_rows<T: DeserializeOwned>(
    backend: &dyn UiLeaseBackend,
) -> Result<BTreeMap<String, T>, String> {
    let raw = backend.load_all()?;
    let mut rows = BTreeMap::new();
    for (lease_id, payload) in raw {
        let row = serde_json::from_value(payload)
            .map_err(|e| format!("decode ui lease '{lease_id}': {e}"))?;
        rows.insert(lease_id, row);
    }
    Ok(rows)
}

pub(crate) fn save_rows<T: Serialize>(
    backend: &dyn UiLeaseBackend,
    rows: &BTreeMap<String, T>,
) -> Result<(), String> {
    let mut encoded = BTreeMap::new();
    for (lease_id, row) in rows {
        let payload =
            serde_json::to_value(row).map_err(|e| format!("encode ui lease '{lease_id}': {e}"))?;
        encoded.insert(lease_id.clone(), payload);
    }
    backend.replace_all(&encoded)
}
