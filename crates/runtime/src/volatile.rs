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
use crate::manifest::SettingsScope;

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

/// Scoped settings override key ordered by precedence (`Global < Tenant < User < Workspace`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum SettingsScopeKey {
    Global,
    Tenant {
        tenant_id: String,
    },
    User {
        tenant_id: String,
        user_id: String,
    },
    Workspace {
        tenant_id: String,
        workspace_id: String,
    },
}

impl SettingsScopeKey {
    pub fn scope(&self) -> SettingsScope {
        match self {
            Self::Global => SettingsScope::Global,
            Self::Tenant { .. } => SettingsScope::Tenant,
            Self::User { .. } => SettingsScope::User,
            Self::Workspace { .. } => SettingsScope::Workspace,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Global => Ok(()),
            Self::Tenant { tenant_id } => validate_scope_segment("tenant_id", tenant_id),
            Self::User { tenant_id, user_id } => {
                validate_scope_segment("tenant_id", tenant_id)?;
                validate_scope_segment("user_id", user_id)
            }
            Self::Workspace {
                tenant_id,
                workspace_id,
            } => {
                validate_scope_segment("tenant_id", tenant_id)?;
                validate_scope_segment("workspace_id", workspace_id)
            }
        }
    }

    fn lookup_context(&self) -> SettingsLookupContext {
        match self {
            Self::Global => SettingsLookupContext::default(),
            Self::Tenant { tenant_id } => SettingsLookupContext {
                tenant_id: Some(tenant_id.clone()),
                user_id: None,
                workspace_id: None,
            },
            Self::User { tenant_id, user_id } => SettingsLookupContext {
                tenant_id: Some(tenant_id.clone()),
                user_id: Some(user_id.clone()),
                workspace_id: None,
            },
            Self::Workspace {
                tenant_id,
                workspace_id,
            } => SettingsLookupContext {
                tenant_id: Some(tenant_id.clone()),
                user_id: None,
                workspace_id: Some(workspace_id.clone()),
            },
        }
    }
}

fn validate_scope_segment(name: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("settings scope '{name}' must not be empty"));
    }
    if value.trim() != value {
        return Err(format!(
            "settings scope '{name}' must not have leading or trailing whitespace"
        ));
    }
    Ok(())
}

/// Resolution context specifying which tenant/user/workspace scopes apply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsLookupContext {
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
}

/// Recursively merge `overlay` onto `base` (object keys merge deeply; non-objects replace).
pub fn merge_json_overlay(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(k) {
                    Some(existing) => merge_json_overlay(existing, v),
                    None => {
                        base_map.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (target, replacement) => {
            *target = replacement.clone();
        }
    }
}

struct SettingsEntry {
    spec: SettingsNamespaceSpec,
    cell: Arc<Volatile<Value>>,
    revision: Arc<AtomicU64>,
    next_validator_id: AtomicU64,
    validators: ValidatorList,
    scoped_overrides: Arc<RwLock<BTreeMap<SettingsScopeKey, Value>>>,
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
                    scoped_overrides: Arc::new(RwLock::new(BTreeMap::new())),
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

    /// Validate `value` against JSON Schema and all registered pre-commit validators
    /// without mutating live state (returns `Ok(())` when `namespace` is unmounted).
    pub fn validate_candidate(&self, namespace: &str, value: &Value) -> Result<(), String> {
        let maybe_entry = {
            let guard = self
                .entries
                .read()
                .map_err(|_| "settings registry poisoned".to_string())?;
            guard.get(namespace).map(|entry| {
                let validators: Vec<PreCommitValidator> = entry
                    .validators
                    .read()
                    .map(|v| v.iter().map(|(_, f)| Arc::clone(f)).collect())
                    .unwrap_or_default();
                (entry.spec.json_schema.clone(), validators)
            })
        };
        let Some((schema, validators)) = maybe_entry else {
            return Ok(());
        };
        validate_json_schema(&schema, value, "$")?;
        for validator in validators {
            validator(value)?;
        }
        Ok(())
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

    /// Set a scoped override after validating the effective merged candidate against
    /// JSON Schema and all registered pre-commit validators (fail-closed).
    pub fn set_scoped_override(
        &self,
        namespace: &str,
        key: SettingsScopeKey,
        value: Value,
    ) -> Result<u64, String> {
        key.validate()?;
        let (schema, base_val, overrides_ref, existing_overrides, revision, validators) = {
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
            let snapshot_overrides = entry
                .scoped_overrides
                .read()
                .map(|m| m.clone())
                .map_err(|_| "scoped overrides lock poisoned".to_string())?;
            (
                entry.spec.json_schema.clone(),
                (*entry.cell.get()).clone(),
                Arc::clone(&entry.scoped_overrides),
                snapshot_overrides,
                Arc::clone(&entry.revision),
                snapshot_validators,
            )
        };

        let mut candidate_map = existing_overrides;
        candidate_map.insert(key.clone(), value.clone());
        let candidate = apply_scoped_layers(&base_val, &candidate_map, &key.lookup_context());
        validate_json_schema(&schema, &candidate, "$")?;
        for validator in validators {
            validator(&candidate)?;
        }

        {
            let mut map = overrides_ref
                .write()
                .map_err(|_| "scoped overrides lock poisoned".to_string())?;
            map.insert(key, value);
        }
        Ok(revision.fetch_add(1, Ordering::AcqRel).saturating_add(1))
    }

    /// Remove an existing scoped override, returning `true` if one was removed.
    pub fn remove_scoped_override(
        &self,
        namespace: &str,
        key: &SettingsScopeKey,
    ) -> Result<bool, String> {
        let (overrides_ref, revision) = {
            let guard = self
                .entries
                .read()
                .map_err(|_| "settings registry poisoned".to_string())?;
            let entry = guard
                .get(namespace)
                .ok_or_else(|| format!("unknown settings namespace: {namespace}"))?;
            (
                Arc::clone(&entry.scoped_overrides),
                Arc::clone(&entry.revision),
            )
        };
        let removed = {
            let mut map = overrides_ref
                .write()
                .map_err(|_| "scoped overrides lock poisoned".to_string())?;
            map.remove(key).is_some()
        };
        if removed {
            revision.fetch_add(1, Ordering::AcqRel);
        }
        Ok(removed)
    }

    /// List all raw scoped overrides for `namespace`.
    pub fn list_scoped_overrides(&self, namespace: &str) -> Vec<(SettingsScopeKey, Value)> {
        let Ok(guard) = self.entries.read() else {
            return Vec::new();
        };
        let Some(entry) = guard.get(namespace) else {
            return Vec::new();
        };
        entry
            .scoped_overrides
            .read()
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    }

    /// List all scoped overrides for `namespace` with secret fields redacted.
    pub fn list_scoped_overrides_redacted(
        &self,
        namespace: &str,
    ) -> Vec<(SettingsScopeKey, Value)> {
        let Ok(guard) = self.entries.read() else {
            return Vec::new();
        };
        let Some(entry) = guard.get(namespace) else {
            return Vec::new();
        };
        let secrets: BTreeSet<&str> = entry
            .spec
            .secret_fields
            .iter()
            .map(String::as_str)
            .collect();
        entry
            .scoped_overrides
            .read()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), redact_value(v, &secrets)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resolve effective settings applying strict precedence:
    /// `base -> Global -> Tenant -> User -> Workspace` (strictly tenant-fenced).
    pub fn resolve_scoped(&self, namespace: &str, ctx: &SettingsLookupContext) -> Option<Value> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(namespace)?;
        let base = entry.cell.get();
        let overrides = entry.scoped_overrides.read().ok()?;
        Some(apply_scoped_layers(base.as_ref(), &overrides, ctx))
    }

    /// Resolve effective scoped settings with all declared secret fields redacted.
    pub fn resolve_scoped_redacted(
        &self,
        namespace: &str,
        ctx: &SettingsLookupContext,
    ) -> Option<Value> {
        let guard = self.entries.read().ok()?;
        let entry = guard.get(namespace)?;
        let base = entry.cell.get();
        let overrides = entry.scoped_overrides.read().ok()?;
        let resolved = apply_scoped_layers(base.as_ref(), &overrides, ctx);
        let secrets: BTreeSet<&str> = entry
            .spec
            .secret_fields
            .iter()
            .map(String::as_str)
            .collect();
        Some(redact_value(&resolved, &secrets))
    }
}

fn apply_scoped_layers(
    base: &Value,
    overrides: &BTreeMap<SettingsScopeKey, Value>,
    ctx: &SettingsLookupContext,
) -> Value {
    let mut resolved = base.clone();
    if let Some(overlay) = overrides.get(&SettingsScopeKey::Global) {
        merge_json_overlay(&mut resolved, overlay);
    }
    if let Some(tenant_id) = ctx
        .tenant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(overlay) = overrides.get(&SettingsScopeKey::Tenant {
            tenant_id: tenant_id.to_string(),
        }) {
            merge_json_overlay(&mut resolved, overlay);
        }
        if let Some(user_id) = ctx
            .user_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(overlay) = overrides.get(&SettingsScopeKey::User {
                tenant_id: tenant_id.to_string(),
                user_id: user_id.to_string(),
            }) {
                merge_json_overlay(&mut resolved, overlay);
            }
        }
        if let Some(workspace_id) = ctx
            .workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(overlay) = overrides.get(&SettingsScopeKey::Workspace {
                tenant_id: tenant_id.to_string(),
                workspace_id: workspace_id.to_string(),
            }) {
                merge_json_overlay(&mut resolved, overlay);
            }
        }
    }
    resolved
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

/// Recursively redact configured secret fields (supporting both top-level keys
/// and nested dot-paths like `"auth.client_secret"`), preserving empty strings
/// and `null` defaults instead of turning unset secrets into `"[REDACTED]"`.
pub fn redact_value(value: &Value, secret_fields: &BTreeSet<&str>) -> Value {
    redact_value_at_path(value, secret_fields, "")
}

fn redact_value_at_path(value: &Value, secret_fields: &BTreeSet<&str>, prefix: &str) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let child_path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                let matches_secret = secret_fields.contains(child_path.as_str())
                    || (prefix.is_empty() && secret_fields.contains(k.as_str()));
                if matches_secret {
                    if v.is_null() || v.as_str() == Some("") {
                        out.insert(k.clone(), v.clone());
                    } else {
                        out.insert(k.clone(), Value::String("[REDACTED]".into()));
                    }
                } else {
                    out.insert(
                        k.clone(),
                        redact_value_at_path(v, secret_fields, &child_path),
                    );
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| redact_value_at_path(item, secret_fields, prefix))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
#[path = "volatile_tests.rs"]
mod tests;
