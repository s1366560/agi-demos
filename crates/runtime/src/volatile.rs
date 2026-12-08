//! Reactive live configuration (`Volatile<T>`) and typed `SettingsRegistry`.
//!
//! Mirrors DeepSeek Harness's `Volatile<T>` + settings schema registry:
//! - Lock-free reads via `ArcSwap<T>` on the hot path.
//! - Live hot-reloading with subscriber callbacks bound to `EffectStack`.
//! - Declarative JSON Schema + secret-field redaction so Web/Desktop UI renders
//!   validated settings forms automatically without exposing secrets.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::effect::EffectStack;

type ChangeListener<T> = Arc<dyn Fn(&T) + Send + Sync>;
type ListenerList<T> = Arc<RwLock<Vec<(u64, ChangeListener<T>)>>>;

/// Lock-free reactive configuration cell that notifies subscribers on update.
pub struct Volatile<T> {
    value: ArcSwap<T>,
    next_id: AtomicU64,
    listeners: ListenerList<T>,
}

impl<T: Send + Sync + 'static> Volatile<T> {
    pub fn new(initial: T) -> Self {
        Self {
            value: ArcSwap::from_pointee(initial),
            next_id: AtomicU64::new(1),
            listeners: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Lock-free snapshot read of the current configuration value.
    pub fn get(&self) -> Arc<T> {
        self.value.load_full()
    }

    /// Atomically swap the value and notify all active subscribers.
    pub fn set(&self, next: T) {
        let arc = Arc::new(next);
        self.value.store(Arc::clone(&arc));
        let listeners: Vec<ChangeListener<T>> = self
            .listeners
            .read()
            .map(|g| g.iter().map(|(_, cb)| Arc::clone(cb)).collect())
            .unwrap_or_default();
        for cb in listeners {
            cb(arc.as_ref());
        }
    }

    /// Subscribe to live updates, attaching the disposer to `effects`.
    pub fn subscribe(&self, effects: &EffectStack, callback: impl Fn(&T) + Send + Sync + 'static) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.listeners.write() {
            guard.push((id, Arc::new(callback)));
        }
        let listeners = Arc::clone(&self.listeners);
        effects.push_sync(move || {
            if let Ok(mut guard) = listeners.write() {
                guard.retain(|(existing, _)| *existing != id);
            }
        });
    }
}

/// Declarative descriptor for a plugin/subsystem settings namespace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsNamespaceSpec {
    pub namespace: String,
    pub title: String,
    pub description: String,
    pub json_schema: Value,
    pub default_value: Value,
    #[serde(default)]
    pub secret_fields: Vec<String>,
}

struct SettingsEntry {
    spec: SettingsNamespaceSpec,
    cell: Arc<Volatile<Value>>,
}

/// Central reactive registry of all live runtime settings namespaces.
#[derive(Default, Clone)]
pub struct SettingsRegistry {
    entries: Arc<RwLock<BTreeMap<String, SettingsEntry>>>,
}

impl SettingsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a settings namespace on `effects` and return its live `Volatile<Value>`.
    pub fn register(
        &self,
        spec: SettingsNamespaceSpec,
        effects: &EffectStack,
    ) -> Arc<Volatile<Value>> {
        let ns = spec.namespace.clone();
        let cell = Arc::new(Volatile::new(spec.default_value.clone()));
        if let Ok(mut guard) = self.entries.write() {
            guard.insert(
                ns.clone(),
                SettingsEntry {
                    spec,
                    cell: Arc::clone(&cell),
                },
            );
        }
        let entries = Arc::clone(&self.entries);
        effects.push_sync(move || {
            if let Ok(mut guard) = entries.write() {
                guard.remove(&ns);
            }
        });
        cell
    }

    /// List all registered settings schemas for dynamic UI form generation.
    pub fn schemas(&self) -> Vec<SettingsNamespaceSpec> {
        self.entries
            .read()
            .map(|g| g.values().map(|e| e.spec.clone()).collect())
            .unwrap_or_default()
    }

    /// Read a namespace value with all declared `secret_fields` redacted.
    pub fn get_redacted(&self, namespace: &str) -> Option<Value> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(namespace)?;
        let current = entry.cell.get();
        let secrets: BTreeSet<&str> = entry
            .spec
            .secret_fields
            .iter()
            .map(String::as_str)
            .collect();
        Some(redact_value(current.as_ref(), &secrets))
    }

    /// Update a namespace live and trigger its `Volatile<Value>` subscribers.
    pub fn update(&self, namespace: &str, value: Value) -> Result<(), String> {
        let cell = {
            let guard = self
                .entries
                .read()
                .map_err(|_| "settings registry poisoned".to_string())?;
            guard
                .get(namespace)
                .map(|e| Arc::clone(&e.cell))
                .ok_or_else(|| format!("unknown settings namespace: {namespace}"))?
        };
        cell.set(value);
        Ok(())
    }
}

fn redact_value(value: &Value, secret_fields: &BTreeSet<&str>) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if secret_fields.contains(k.as_str()) {
                    out.insert(k.clone(), Value::String("[REDACTED]".into()));
                } else {
                    out.insert(k.clone(), redact_value(v, secret_fields));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| redact_value(item, secret_fields))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn volatile_notifies_and_cleans_up_on_effect_dispose() {
        let effects = EffectStack::new();
        let cell = Volatile::new(10u32);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        {
            let seen = Arc::clone(&seen);
            cell.subscribe(&effects, move |v| seen.lock().unwrap().push(*v));
        }
        cell.set(20);
        assert_eq!(*cell.get(), 20);
        assert_eq!(*seen.lock().unwrap(), vec![20]);

        futures::executor::block_on(effects.dispose());
        cell.set(30);
        assert_eq!(*cell.get(), 30);
        assert_eq!(*seen.lock().unwrap(), vec![20]);
    }

    #[test]
    fn settings_registry_redacts_secret_fields() {
        let effects = EffectStack::new();
        let registry = SettingsRegistry::new();
        let _cell = registry.register(
            SettingsNamespaceSpec {
                namespace: "llm".into(),
                title: "LLM".into(),
                description: "Provider settings".into(),
                json_schema: json!({"type": "object"}),
                default_value: json!({"model": "gpt-4o", "api_key": "sk-secret"}),
                secret_fields: vec!["api_key".into()],
            },
            &effects,
        );
        let redacted = registry.get_redacted("llm").unwrap();
        assert_eq!(redacted["model"], "gpt-4o");
        assert_eq!(redacted["api_key"], "[REDACTED]");
    }
}
