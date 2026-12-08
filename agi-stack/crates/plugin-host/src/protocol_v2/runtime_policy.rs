//! Optional failure isolation and volatile config-only hot updates for protocol v2.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::runtime::RuntimeV2Error;
use super::JsonSchemaV2;

/// JSON Schema property extension marking a config key eligible for live
/// config-only updates without retiring or rebuilding the active generation.
pub const VOLATILE_SCHEMA_EXTENSION_KEY: &str = "x-memstack-volatile";

/// Staging/startup failure handling policy for a profile entry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailurePolicyV2 {
    #[default]
    Required,
    Optional,
}

/// Diagnostic record captured when an [`FailurePolicyV2::Optional`] entry fails
/// activation and the generation degrades cleanly instead of NACKing the target.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct DegradedEntryV2 {
    pub entry_id: String,
    pub module_ref: String,
    pub reason: String,
}

pub type VolatileConfigListenerV2 = Arc<dyn Fn(&str, &BTreeMap<String, Value>) + Send + Sync>;

struct EntryConfigState {
    config: BTreeMap<String, Value>,
    config_schema: JsonSchemaV2,
    volatile_keys: BTreeSet<String>,
}

/// Thread-safe per-generation live config store supporting schema-validated
/// volatile-only hot updates under active generation leases.
#[derive(Default)]
pub(super) struct VolatileConfigStoreV2 {
    entries: RwLock<BTreeMap<String, EntryConfigState>>,
    listeners: RwLock<Vec<VolatileConfigListenerV2>>,
}

impl VolatileConfigStoreV2 {
    pub(super) fn from_entries(
        items: impl IntoIterator<Item = (String, BTreeMap<String, Value>, JsonSchemaV2)>,
    ) -> Self {
        let mut entries = BTreeMap::new();
        for (entry_id, config, config_schema) in items {
            let volatile_keys = extract_volatile_keys(&config_schema);
            entries.insert(
                entry_id,
                EntryConfigState {
                    config,
                    config_schema,
                    volatile_keys,
                },
            );
        }
        Self {
            entries: RwLock::new(entries),
            listeners: RwLock::new(Vec::new()),
        }
    }

    pub(super) fn get(&self, entry_id: &str) -> Option<BTreeMap<String, Value>> {
        self.entries
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(entry_id)
            .map(|state| state.config.clone())
    }

    pub(super) fn volatile_keys(&self, entry_id: &str) -> Option<BTreeSet<String>> {
        self.entries
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(entry_id)
            .map(|state| state.volatile_keys.clone())
    }

    pub(super) fn subscribe(&self, listener: VolatileConfigListenerV2) {
        self.listeners
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(listener);
    }

    pub(super) fn apply_patch(
        &self,
        entry_id: &str,
        patch: BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, Value>, RuntimeV2Error> {
        let updated = {
            let mut entries = self.entries.write().unwrap_or_else(|p| p.into_inner());
            let state = entries
                .get_mut(entry_id)
                .ok_or_else(|| RuntimeV2Error::UnknownConfigEntry(entry_id.to_owned()))?;
            for key in patch.keys() {
                if !state.volatile_keys.contains(key) {
                    return Err(RuntimeV2Error::NonVolatileConfigKey {
                        entry_id: entry_id.to_owned(),
                        key: key.clone(),
                    });
                }
            }
            let mut candidate = state.config.clone();
            for (k, v) in patch {
                candidate.insert(k, v);
            }
            validate_candidate_config(entry_id, &state.config_schema, &candidate)?;
            state.config = candidate.clone();
            candidate
        };

        let listeners = self
            .listeners
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for listener in listeners {
            listener(entry_id, &updated);
        }
        Ok(updated)
    }
}

/// Extract property names marked `"x-memstack-volatile": true` in a draft 2020-12 object schema.
pub fn extract_volatile_keys(schema: &JsonSchemaV2) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return out;
    };
    for (key, prop_schema) in props {
        if prop_schema
            .get(VOLATILE_SCHEMA_EXTENSION_KEY)
            .and_then(Value::as_bool)
            == Some(true)
        {
            out.insert(key.clone());
        }
    }
    out
}

fn validate_candidate_config(
    entry_id: &str,
    schema: &JsonSchemaV2,
    candidate: &BTreeMap<String, Value>,
) -> Result<(), RuntimeV2Error> {
    let schema_value =
        serde_json::to_value(schema).map_err(|error| RuntimeV2Error::InvalidModuleConfig {
            entry_id: entry_id.to_owned(),
            detail: format!("invalid config schema: {error}"),
        })?;
    let compiled = jsonschema::draft202012::new(&schema_value).map_err(|error| {
        RuntimeV2Error::InvalidModuleConfig {
            entry_id: entry_id.to_owned(),
            detail: format!("invalid config schema: {error}"),
        }
    })?;
    let object = Value::Object(
        candidate
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<Map<String, Value>>(),
    );
    if let Err(error) = compiled.validate(&object) {
        return Err(RuntimeV2Error::InvalidModuleConfig {
            entry_id: entry_id.to_owned(),
            detail: error.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "runtime_policy_tests.rs"]
mod tests;
