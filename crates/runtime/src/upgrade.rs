//! Cooperative quiescence for replaceable plugin executions. Cancellation and
//! grant changes deliberately bypass admission. The installer owns the timer.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::{HostEventBus, RuntimeError, RuntimeResult};
use futures::channel::oneshot;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(crate) struct Executions {
    next: u64,
    cancel: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
    active: BTreeMap<u64, String>,
    replacing: BTreeSet<String>,
    paused: BTreeMap<u64, oneshot::Sender<bool>>,
}

type Registry = Arc<Mutex<Executions>>;

pub struct Execution {
    registry: Registry,
    key: u64,
    grants: Option<(crate::PermissionGrantTable, String, Vec<String>)>,
}

#[must_use]
pub struct Replacement {
    registry: Registry,
    rows: BTreeSet<String>,
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other("plugin replacement pending or unconfirmed".into())
}

impl HostEventBus {
    pub fn enter_execution(&self, plugin: &str) -> RuntimeResult<Execution> {
        let mut state = self.executions.lock().map_err(|_| unavailable())?;
        if state.replacing.contains(plugin) {
            return Err(unavailable());
        }
        state.next = state.next.checked_add(1).ok_or_else(unavailable)?;
        let key = state.next;
        state.active.insert(key, plugin.to_owned());
        let grants = self.execution_grants.get().map(|table| {
            (
                table.clone(),
                plugin.to_owned(),
                table.plugin_grants(plugin),
            )
        });
        Ok(Execution {
            registry: self.executions.clone(),
            key,
            grants,
        })
    }

    /// Invalidate tickets before notifying any callback. A later re-enable
    /// must not make stale tickets valid even if grants are identical.
    pub fn revoke_executions(&self, plugin: &str) {
        let mut state = self.executions.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<_> = state
            .active
            .iter()
            .filter(|(_, row)| row.as_str() == plugin)
            .map(|(k, _)| *k)
            .collect();
        let mut stopped = Vec::new();
        for key in keys {
            state.active.remove(&key);
            stopped.push((state.cancel.remove(&key), state.paused.remove(&key)));
        }
        drop(state);
        for (cancel, waiter) in stopped {
            if let Some(cancel) = cancel {
                cancel();
            }
            if let Some(waiter) = waiter {
                let _ = waiter.send(false);
            }
        }
    }

    pub fn begin_replacement(&self, affected: &[String]) -> RuntimeResult<Replacement> {
        let rows: BTreeSet<_> = affected.iter().cloned().collect();
        let mut state = self.executions.lock().map_err(|_| unavailable())?;
        if !state.replacing.is_disjoint(&rows) {
            return Err(unavailable());
        }
        state.replacing.extend(rows.iter().cloned());
        Ok(Replacement {
            registry: self.executions.clone(),
            rows,
        })
    }
}

impl Execution {
    pub fn on_revoke(&self, cancel: impl FnOnce() + Send + 'static) {
        let mut state = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        if state.active.contains_key(&self.key) {
            state.cancel.insert(self.key, Box::new(cancel));
        } else {
            drop(state);
            cancel();
        }
    }

    pub fn authorized(&self) -> bool {
        self.registry
            .lock()
            .is_ok_and(|state| state.active.contains_key(&self.key))
            && self
                .grants
                .as_ref()
                .is_none_or(|(table, plugin, initial)| table.same_grants(plugin, initial))
    }

    pub fn requested(&self) -> bool {
        let state = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        state
            .active
            .get(&self.key)
            .is_none_or(|row| state.replacing.contains(row))
    }

    /// Caller must flush progress and resolve side effects BEFORE yielding.
    /// A dropped receiver cannot leave a future execution registered.
    pub async fn checkpoint(&self) -> RuntimeResult<bool> {
        let mut waited = false;
        loop {
            let rx = {
                let mut state = self.registry.lock().map_err(|_| unavailable())?;
                let row = state.active.get(&self.key).ok_or_else(unavailable)?;
                if !state.replacing.contains(row) {
                    return Ok(waited);
                }
                if state.paused.contains_key(&self.key) {
                    return Err(unavailable());
                }
                let (tx, rx) = oneshot::channel();
                state.paused.insert(self.key, tx);
                rx
            };
            if !rx.await.unwrap_or(false) {
                return Err(unavailable());
            }
            waited = true;
        }
    }
}

impl Drop for Execution {
    fn drop(&mut self) {
        let mut state = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        state.active.remove(&self.key);
        state.paused.remove(&self.key);
        state.cancel.remove(&self.key);
    }
}

impl Replacement {
    pub fn ready(&self) -> bool {
        self.registry.lock().is_ok_and(|state| {
            state
                .active
                .iter()
                .all(|(key, row)| !self.rows.contains(row) || state.paused.contains_key(key))
        })
    }

    pub fn finish(mut self, verified: bool) {
        self.release(verified);
    }

    fn release(&mut self, verified: bool) {
        if self.rows.is_empty() {
            return;
        }
        let mut state = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<_> = state
            .active
            .iter()
            .filter(|(_, row)| self.rows.contains(*row))
            .map(|(k, _)| *k)
            .collect();
        let mut notify = Vec::new();
        for key in keys {
            if let Some(tx) = state.paused.remove(&key) {
                notify.push(tx);
            }
            if !verified {
                state.active.remove(&key);
            }
        }
        for row in std::mem::take(&mut self.rows) {
            state.replacing.remove(&row);
        }
        drop(state);
        for tx in notify {
            let _ = tx.send(verified);
        }
    }
}

impl Drop for Replacement {
    fn drop(&mut self) {
        self.release(false);
    }
}
