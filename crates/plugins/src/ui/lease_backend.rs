//! Pluggable multi-replica persistence backend for UI panel/session leases.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// Type alias for the atomic transactional mutation callback passed to [`UiLeaseBackend::transact`].
pub type UiLeaseTxnFn<'a> = &'a mut (dyn FnMut(BTreeMap<String, Value>) -> Result<Option<BTreeMap<String, Value>>, String>
             + Send);

/// Optional distributed persistence backend for multi-replica Cloud deployments
/// (e.g. PostgreSQL `client_ui_leases`).
pub trait UiLeaseBackend: Send + Sync {
    /// Load every persisted UI lease row keyed by `lease_id`.
    fn load_all(&self) -> Result<BTreeMap<String, Value>, String>;

    /// Fetch a single persisted UI lease row by `lease_id`.
    /// Backends should override this with an indexed single-row lookup.
    fn get(&self, lease_id: &str) -> Result<Option<Value>, String> {
        Ok(self.load_all()?.remove(lease_id))
    }

    /// Atomically replace the persisted UI lease set for this profile/project.
    fn replace_all(&self, rows: &BTreeMap<String, Value>) -> Result<(), String>;

    /// Execute an atomic read-modify-write transaction over the persisted UI lease
    /// set under a distributed exclusive lock (e.g., PostgreSQL `pg_advisory_xact_lock`).
    ///
    /// Reads must execute *after* acquiring the lock, and writes must commit
    /// before releasing it. Returning `Ok(None)` from `mutate` leaves storage
    /// unchanged and rolls back the transaction.
    fn transact(&self, mutate: UiLeaseTxnFn<'_>) -> Result<(), String>;
}

pub(crate) fn get_row<T: DeserializeOwned>(
    backend: &dyn UiLeaseBackend,
    lease_id: &str,
) -> Result<Option<T>, String> {
    let Some(payload) = backend.get(lease_id)? else {
        return Ok(None);
    };
    serde_json::from_value(payload)
        .map(Some)
        .map_err(|e| format!("decode ui lease '{lease_id}': {e}"))
}

pub(crate) fn load_rows<T: DeserializeOwned>(
    backend: &dyn UiLeaseBackend,
) -> Result<BTreeMap<String, T>, String> {
    let raw = backend.load_all()?;
    decode_rows(raw)
}

pub(crate) fn save_rows<T: Serialize>(
    backend: &dyn UiLeaseBackend,
    rows: &BTreeMap<String, T>,
) -> Result<(), String> {
    let encoded = encode_rows(rows)?;
    backend.replace_all(&encoded)
}

/// Run an atomic read-modify-write transaction over typed lease rows, preserving
/// domain error types `E` separately from backend I/O failures.
///
/// The closure `f` receives mutable rows and returns `Ok((dirty, value))`:
/// - `dirty == true` commits the modified rows inside the same transaction.
/// - `dirty == false` or `Err(domain_err)` aborts any write and releases the lock.
pub(crate) fn transact_rows<T, R, E, F>(
    backend: &dyn UiLeaseBackend,
    storage_err: impl Fn() -> E,
    mut f: F,
) -> Result<R, E>
where
    T: DeserializeOwned + Serialize,
    F: FnMut(&mut BTreeMap<String, T>) -> Result<(bool, R), E> + Send,
    R: Send,
    E: Send,
{
    let mut outcome: Option<Result<R, E>> = None;
    let mut callback =
        |raw: BTreeMap<String, Value>| -> Result<Option<BTreeMap<String, Value>>, String> {
            let mut rows = decode_rows::<T>(raw)?;
            match f(&mut rows) {
                Ok((true, value)) => {
                    let encoded = encode_rows(&rows)?;
                    outcome = Some(Ok(value));
                    Ok(Some(encoded))
                }
                Ok((false, value)) => {
                    outcome = Some(Ok(value));
                    Ok(None)
                }
                Err(err) => {
                    outcome = Some(Err(err));
                    Ok(None)
                }
            }
        };
    backend.transact(&mut callback).map_err(|_| storage_err())?;
    outcome.unwrap_or_else(|| Err(storage_err()))
}

fn decode_rows<T: DeserializeOwned>(
    raw: BTreeMap<String, Value>,
) -> Result<BTreeMap<String, T>, String> {
    let mut rows = BTreeMap::new();
    for (lease_id, payload) in raw {
        let row = serde_json::from_value(payload)
            .map_err(|e| format!("decode ui lease '{lease_id}': {e}"))?;
        rows.insert(lease_id, row);
    }
    Ok(rows)
}

fn encode_rows<T: Serialize>(
    rows: &BTreeMap<String, T>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut encoded = BTreeMap::new();
    for (lease_id, row) in rows {
        let payload =
            serde_json::to_value(row).map_err(|e| format!("encode ui lease '{lease_id}': {e}"))?;
        encoded.insert(lease_id.clone(), payload);
    }
    Ok(encoded)
}
