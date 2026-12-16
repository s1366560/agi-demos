//! Profile-specific credentials bound to the destinations in the manifest.
use std::collections::BTreeSet;

use agistack_runtime::{collect_secret_field_names, PluginManifestV2};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::manager::PluginManager;

pub(super) fn secret_scope<'a>(
    manifest: &'a PluginManifestV2,
    secret: &str,
) -> impl Iterator<Item = &'a str> {
    manifest
        .settings
        .schema
        .as_ref()
        .and_then(|schema| {
            schema
                .get("properties")?
                .get(secret)?
                .get("x-secret-scope")?
                .as_array()
        })
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Build a colon-free, slash-free, dotdot-free vault key for a plugin config secret field.
///
/// Strictly satisfies `ApplicationCredentialVault::build_scoped_key` validation rules.
fn config_secret_key(field_path: &str) -> String {
    let mut encoded = String::with_capacity(field_path.len() + 16);
    encoded.push_str("__host_cfg__.");
    for ch in field_path.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            if ch == '.' && encoded.ends_with('.') {
                encoded.push_str("_2e_");
            } else {
                encoded.push(ch);
            }
        } else {
            encoded.push_str(&format!("_{:02x}_", ch as u32));
        }
    }
    encoded
}

/// Profiles sharing a data directory have independent patches but share a vault.
/// A separate slot prevents ordinary credentials and bound records from being
/// interpreted as each other, even across plugin upgrades.
pub(super) struct ConfigSecret<'a> {
    pub key: String,
    pub legacy: Option<String>,
    scope: Vec<&'a str>,
}

impl<'a> ConfigSecret<'a> {
    pub fn new(manager: &PluginManager, manifest: &'a PluginManifestV2, field: &str) -> Self {
        let scope: Vec<_> = secret_scope(manifest, field).collect();
        let key = config_secret_key(field);
        if scope.is_empty() {
            return Self {
                key,
                legacy: None,
                scope,
            };
        }
        let digest = Sha256::digest(json!([manager.profile_name, field]).to_string());
        Self {
            key: format!("__host_cfg_scope_{digest:x}"),
            legacy: Some(key),
            scope,
        }
    }

    fn destination(&self, config: &Value) -> Option<Value> {
        self.scope
            .iter()
            .map(|&key| Some((key.to_owned(), config.get(key)?.clone())))
            .collect::<Option<serde_json::Map<_, _>>>()
            .map(Value::Object)
    }

    pub fn encode(&self, value: String, config: &Value) -> Result<String, String> {
        if self.scope.is_empty() {
            return Ok(value);
        }
        let destination = self.destination(config).ok_or("CONFIG_INVALID")?;
        Ok(json!([destination, value]).to_string())
    }

    pub fn decode(&self, record: String, config: &Value) -> Option<String> {
        if self.scope.is_empty() {
            return Some(record);
        }
        let (destination, value): (Value, String) = serde_json::from_str(&record).ok()?;
        (destination == self.destination(config)? && !value.is_empty()).then_some(value)
    }
}

impl PluginManager {
    /// Cleanup and rollback also accept legacy slots written before upgrade.
    pub(crate) fn config_secret_keys(&self, manifest: &PluginManifestV2) -> BTreeSet<String> {
        collect_secret_field_names(manifest)
            .iter()
            .flat_map(|field| {
                let slot = ConfigSecret::new(self, manifest, field);
                std::iter::once(slot.key).chain(slot.legacy)
            })
            .collect()
    }
}
