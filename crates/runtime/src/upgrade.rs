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
    factories: BTreeMap<String, RestartFactory>,
    handlers: BTreeMap<String, (u64, RestartHandler)>,
    cancel: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
    active: BTreeMap<u64, String>,
    replacing: BTreeSet<String>,
    paused: BTreeMap<u64, oneshot::Sender<bool>>,
}

/// Host-only producer of opaque, one-time installation witnesses.
pub type RestartFactory = Arc<dyn Fn(&str) -> Option<RestartTicket> + Send + Sync>;
type RestartHandler =
    Arc<dyn Fn(Vec<String>) -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone)]
pub struct RestartTicket {
    pub id: String,
    invalidate: Arc<dyn Fn() + Send + Sync>,
}

impl RestartTicket {
    pub fn new(id: String, invalidate: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            id,
            invalidate: Arc::new(invalidate),
        }
    }

    pub fn invalidate(&self) {
        (self.invalidate)();
    }
}

impl crate::ScopedHostApi {
    /// A plugin can receive only its own opaque tickets. These carry no
    /// authority: recovery still needs a live, principal-bound journal.
    pub fn on_recovered_replacements<F, Fut>(&self, f: F) -> RuntimeResult<()>
    where
        F: Fn(Vec<String>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let registry = self.kernel.events().upgrade_slots.clone();
        let id = self.resource_id.clone();
        let mut state = registry.lock().map_err(|_| unavailable())?;
        if self.effects().state() != crate::EffectState::Active {
            return Err(unavailable());
        }
        state.next = state.next.checked_add(1).ok_or_else(unavailable)?;
        let generation = state.next;
        state.handlers.insert(
            id.clone(),
            (generation, Arc::new(move |tickets| Box::pin(f(tickets)))),
        );
        drop(state);
        self.on_dispose_sync(move || {
            if let Ok(mut state) = registry.lock() {
                if state
                    .handlers
                    .get(&id)
                    .is_some_and(|(n, _)| *n == generation)
                {
                    state.handlers.remove(&id);
                }
            }
        });
        Ok(())
    }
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
        let mut state = self.upgrade_slots.lock().map_err(|_| unavailable())?;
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
            registry: self.upgrade_slots.clone(),
            key,
            grants,
        })
    }

    /// Invalidate tickets before notifying any callback. A later re-enable
    /// must not make stale tickets valid even if grants are identical.
    pub fn revoke_executions(&self, plugin: &str) {
        let mut state = self.upgrade_slots.lock().unwrap_or_else(|e| e.into_inner());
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
        self.begin_recoverable_replacement(affected, None)
    }

    pub async fn restore_replacements(&self, plugin: &str, ids: Vec<String>) {
        let handler = self
            .upgrade_slots
            .lock()
            .ok()
            .and_then(|s| s.handlers.get(plugin).map(|(_, h)| h.clone()));
        if let Some(handler) = handler {
            handler(ids).await;
        }
    }

    pub fn begin_recoverable_replacement(
        &self,
        affected: &[String],
        factory: Option<RestartFactory>,
    ) -> RuntimeResult<Replacement> {
        let rows: BTreeSet<_> = affected.iter().cloned().collect();
        let mut state = self.upgrade_slots.lock().map_err(|_| unavailable())?;
        if !state.replacing.is_disjoint(&rows) {
            return Err(unavailable());
        }
        if let Some(factory) = factory {
            state
                .factories
                .extend(rows.iter().map(|id| (id.clone(), factory.clone())));
        }
        state.replacing.extend(rows.iter().cloned());
        Ok(Replacement {
            registry: self.upgrade_slots.clone(),
            rows,
        })
    }
}

impl Execution {
    pub fn restart_ticket(&self) -> Option<RestartTicket> {
        let state = self.registry.lock().ok()?;
        let id = state.active.get(&self.key)?.clone();
        let factory = state.factories.get(&id)?.clone();
        drop(state);
        factory(&id)
    }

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
                .is_none_or(|(table, plugin, initial)| table.same_execution_grants(plugin, initial))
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
            state.factories.remove(&row);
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
