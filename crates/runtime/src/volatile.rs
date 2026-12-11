//! Reactive live configuration (`Volatile<T>`) and typed `SettingsRegistry`.
//!
//! Mirrors DeepSeek Harness's `Volatile<T>` + settings schema registry:
//! - Lock-free reads via `ArcSwap<T>` on the hot path.
//! - Live hot-reloading with subscriber callbacks bound to `EffectStack`.
//! - Declarative JSON Schema validation, pre-commit validator hooks, optimistic
//!   revision concurrency control, and secret-field redaction so Web/Desktop UI
//!   renders validated settings forms automatically without exposing secrets.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::effect::EffectStack;

type ChangeListener<T> = Arc<dyn Fn(&T) + Send + Sync>;
type ListenerList<T> = Arc<RwLock<Vec<(u64, ChangeListener<T>)>>>;
type PreCommitValidator = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;
type ValidatorList = Arc<RwLock<Vec<(u64, PreCommitValidator)>>>;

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
    revision: Arc<AtomicU64>,
    next_validator_id: AtomicU64,
    validators: ValidatorList,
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
                    revision: Arc::new(AtomicU64::new(1)),
                    next_validator_id: AtomicU64::new(1),
                    validators: Arc::new(RwLock::new(Vec::new())),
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

    /// Attach a pre-commit validator to `namespace`. If the validator returns `Err`,
    /// `update()` fails before mutating `Volatile<Value>`.
    pub fn register_validator(
        &self,
        namespace: &str,
        effects: &EffectStack,
        validator: impl Fn(&Value) -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<(), String> {
        let (validators, id) = {
            let guard = self
                .entries
                .read()
                .map_err(|_| "settings registry poisoned".to_string())?;
            let entry = guard
                .get(namespace)
                .ok_or_else(|| format!("unknown settings namespace: {namespace}"))?;
            let id = entry.next_validator_id.fetch_add(1, Ordering::Relaxed);
            (Arc::clone(&entry.validators), id)
        };
        if let Ok(mut list) = validators.write() {
            list.push((id, Arc::new(validator)));
        }
        effects.push_sync(move || {
            if let Ok(mut list) = validators.write() {
                list.retain(|(existing, _)| *existing != id);
            }
        });
        Ok(())
    }

    /// List all registered settings schemas for dynamic UI form generation.
    pub fn schemas(&self) -> Vec<SettingsNamespaceSpec> {
        self.entries
            .read()
            .map(|g| g.values().map(|e| e.spec.clone()).collect())
            .unwrap_or_default()
    }

    /// Return the current monotonic revision number of a namespace.
    pub fn revision(&self, namespace: &str) -> Option<u64> {
        self.entries
            .read()
            .ok()?
            .get(namespace)
            .map(|e| e.revision.load(Ordering::Acquire))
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

    /// Read the unredacted in-memory value for host-internal secret preservation.
    pub fn get_raw(&self, namespace: &str) -> Option<Value> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(namespace)?;
        Some((*entry.cell.get()).clone())
    }

    /// Update a namespace live after JSON Schema and pre-commit validator checks.
    pub fn update(&self, namespace: &str, value: Value) -> Result<(), String> {
        self.update_checked(namespace, value, None).map(|_| ())
    }

    /// Update a namespace with optional optimistic concurrency check (`expected_revision`).
    /// Returns the new revision number on success.
    pub fn update_checked(
        &self,
        namespace: &str,
        value: Value,
        expected_revision: Option<u64>,
    ) -> Result<u64, String> {
        let (schema, cell, revision, validators) = {
            let guard = self
                .entries
                .read()
                .map_err(|_| "settings registry poisoned".to_string())?;
            let entry = guard
                .get(namespace)
                .ok_or_else(|| format!("unknown settings namespace: {namespace}"))?;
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

        cell.set(value);
        Ok(new_rev)
    }
}

/// Lightweight, zero-dependency, wasm32-clean JSON Schema Draft-07 subset validator.
///
/// Validates `type`, `enum`, `minimum`, `maximum`, `minLength`, `maxLength`,
/// `required`, `properties`, `items`, and `additionalProperties: false`.
pub fn validate_json_schema(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(schema_obj) = schema.as_object() else {
        return Ok(());
    };

    if let Some(expected_type) = schema_obj.get("type") {
        let matches = match expected_type {
            Value::String(t) => value_matches_type(value, t),
            Value::Array(types) => types
                .iter()
                .filter_map(Value::as_str)
                .any(|t| value_matches_type(value, t)),
            _ => true,
        };
        if !matches {
            return Err(format!(
                "schema validation failed at {path}: expected type {expected_type}"
            ));
        }
    }

    if let Some(Value::Array(allowed)) = schema_obj.get("enum") {
        if !allowed.iter().any(|candidate| candidate == value) {
            return Err(format!(
                "schema validation failed at {path}: value is not one of allowed enum options"
            ));
        }
    }

    if let Some(n) = value.as_f64() {
        if let Some(min) = schema_obj.get("minimum").and_then(Value::as_f64) {
            if n < min {
                return Err(format!(
                    "schema validation failed at {path}: {n} is below minimum {min}"
                ));
            }
        }
        if let Some(max) = schema_obj.get("maximum").and_then(Value::as_f64) {
            if n > max {
                return Err(format!(
                    "schema validation failed at {path}: {n} exceeds maximum {max}"
                ));
            }
        }
    }

    if let Some(s) = value.as_str() {
        let char_len = s.chars().count();
        if let Some(min_len) = schema_obj.get("minLength").and_then(Value::as_u64) {
            if (char_len as u64) < min_len {
                return Err(format!(
                    "schema validation failed at {path}: string length {char_len} < minLength {min_len}"
                ));
            }
        }
        if let Some(max_len) = schema_obj.get("maxLength").and_then(Value::as_u64) {
            if (char_len as u64) > max_len {
                return Err(format!(
                    "schema validation failed at {path}: string length {char_len} > maxLength {max_len}"
                ));
            }
        }
    }

    if let Some(obj) = value.as_object() {
        if let Some(Value::Array(req)) = schema_obj.get("required") {
            for field in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(field) {
                    return Err(format!(
                        "schema validation failed at {path}: missing required field '{field}'"
                    ));
                }
            }
        }
        let props = schema_obj.get("properties").and_then(Value::as_object);
        let disallow_extra = schema_obj
            .get("additionalProperties")
            .and_then(Value::as_bool)
            == Some(false);
        for (k, v) in obj {
            let child_path = format!("{path}.{k}");
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_json_schema(prop_schema, v, &child_path)?;
            } else if disallow_extra {
                return Err(format!(
                    "schema validation failed at {child_path}: additional property not allowed"
                ));
            }
        }
    }

    if let Some(arr) = value.as_array() {
        if let Some(item_schema) = schema_obj.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                validate_json_schema(item_schema, item, &child_path)?;
            }
        }
    }

    Ok(())
}

fn value_matches_type(value: &Value, expected: &str) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            if value.is_i64() || value.is_u64() {
                true
            } else if let Some(f) = value.as_f64() {
                f.fract() == 0.0
            } else {
                false
            }
        }
        _ => true,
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
    fn settings_registry_validates_schema_revisions_and_redacts_secrets() {
        let effects = EffectStack::new();
        let registry = SettingsRegistry::new();
        let cell = registry.register(
            SettingsNamespaceSpec {
                namespace: "llm".into(),
                title: "LLM".into(),
                description: "Provider settings".into(),
                json_schema: json!({
                    "type": "object",
                    "required": ["model"],
                    "properties": {
                        "model": { "type": "string", "minLength": 1 },
                        "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000 },
                        "api_key": { "type": "string" }
                    }
                }),
                default_value: json!({"model": "gpt-4o", "timeout_ms": 5000, "api_key": "sk-secret"}),
                secret_fields: vec!["api_key".into()],
            },
            &effects,
        );

        let redacted = registry.get_redacted("llm").unwrap();
        assert_eq!(redacted["model"], "gpt-4o");
        assert_eq!(redacted["api_key"], "[REDACTED]");
        assert_eq!(registry.revision("llm"), Some(1));

        // Schema violation fails before mutating Volatile.
        assert!(registry
            .update("llm", json!({"model": "gpt-4o", "timeout_ms": 50}))
            .is_err());
        assert_eq!(cell.get()["timeout_ms"], 5000);
        assert_eq!(registry.revision("llm"), Some(1));

        // Pre-commit validator rejects bad update before mutation.
        registry
            .register_validator("llm", &effects, |val| {
                if val["model"] == "forbidden" {
                    Err("forbidden model".into())
                } else {
                    Ok(())
                }
            })
            .unwrap();
        assert!(registry
            .update("llm", json!({"model": "forbidden"}))
            .is_err());

        // Optimistic concurrency check rejects stale revision and advances on match.
        assert!(registry
            .update_checked("llm", json!({"model": "claude-4"}), Some(99))
            .is_err());
        let rev2 = registry
            .update_checked(
                "llm",
                json!({"model": "claude-4", "timeout_ms": 10000}),
                Some(1),
            )
            .unwrap();
        assert_eq!(rev2, 2);
        assert_eq!(cell.get()["model"], "claude-4");
    }
}
