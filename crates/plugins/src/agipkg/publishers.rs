//! Persistent trusted publisher allowlist stored in `<profile_dir>/trusted_publishers.json`.
//!
//! Backward-compatible with all three on-disk formats:
//! - JSON array of base64 Ed25519 public keys: `["<b64>", ...]`
//! - JSON object mapping `key_id -> "<b64>"`
//! - JSON object mapping `key_id -> { "public_key_ed25519": "<b64>", "label": "..." }`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::signature::{key_id_from_public, parse_public_key};
use super::{codec, err};

const MAX_TRUSTED_FILE_BYTES: u64 = 1024 * 1024;
pub(crate) const TRUSTED_PUBLISHERS_FILE: &str = "trusted_publishers.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPublisherEntry {
    pub key_id: String,
    pub public_key_ed25519: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPublisherValue {
    public_key_ed25519: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

/// Read and validate all trusted publisher entries from a JSON file.
pub(crate) fn load_trusted_entries(path: &Path) -> Result<Vec<TrustedPublisherEntry>, String> {
    if !path.try_exists().map_err(err)? {
        return Ok(Vec::new());
    }
    let raw = codec::read_file(path, MAX_TRUSTED_FILE_BYTES)?;
    let doc: Value = serde_json::from_slice(&raw).map_err(err)?;
    parse_trusted_value(&doc)
}

pub(crate) fn parse_trusted_value(doc: &Value) -> Result<Vec<TrustedPublisherEntry>, String> {
    let mut by_id: BTreeMap<String, TrustedPublisherEntry> = BTreeMap::new();
    match doc {
        Value::Object(keys) => {
            for (name, value) in keys {
                let (b64, label) = match value {
                    Value::String(s) => (s.as_str(), None),
                    Value::Object(obj) => {
                        let pk = obj
                            .get("public_key_ed25519")
                            .and_then(Value::as_str)
                            .ok_or("invalid publisher trust configuration")?;
                        let lbl = obj
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        (pk, lbl)
                    }
                    _ => return Err("invalid publisher trust configuration".into()),
                };
                let bytes = parse_public_key(b64)?;
                let derived = key_id_from_public(&bytes);
                if name != &derived {
                    return Err("publisher key ID mismatch".into());
                }
                by_id.insert(
                    derived.clone(),
                    TrustedPublisherEntry {
                        key_id: derived,
                        public_key_ed25519: b64.trim().to_owned(),
                        label,
                    },
                );
            }
        }
        Value::Array(keys) => {
            for value in keys {
                let (b64, label) = match value {
                    Value::String(s) => (s.as_str(), None),
                    Value::Object(obj) => {
                        let pk = obj
                            .get("public_key_ed25519")
                            .and_then(Value::as_str)
                            .ok_or("invalid publisher trust configuration")?;
                        let lbl = obj
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        (pk, lbl)
                    }
                    _ => return Err("invalid publisher trust configuration".into()),
                };
                let bytes = parse_public_key(b64)?;
                let derived = key_id_from_public(&bytes);
                by_id.insert(
                    derived.clone(),
                    TrustedPublisherEntry {
                        key_id: derived,
                        public_key_ed25519: b64.trim().to_owned(),
                        label,
                    },
                );
            }
        }
        _ => return Err("invalid publisher trust configuration".into()),
    }
    Ok(by_id.into_values().collect())
}

pub struct TrustedPublisherStore {
    path: PathBuf,
}

impl TrustedPublisherStore {
    pub fn for_profile(profile_dir: &Path) -> Self {
        Self {
            path: profile_dir.join(TRUSTED_PUBLISHERS_FILE),
        }
    }

    pub fn list(&self) -> Result<Vec<TrustedPublisherEntry>, String> {
        load_trusted_entries(&self.path)
    }

    pub fn add(
        &self,
        public_key_ed25519: &str,
        label: Option<String>,
    ) -> Result<TrustedPublisherEntry, String> {
        let trimmed_key = public_key_ed25519.trim();
        let bytes = parse_public_key(trimmed_key)?;
        let key_id = key_id_from_public(&bytes);
        let clean_label = label.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());

        let mut existing = self.list()?;
        let entry = TrustedPublisherEntry {
            key_id: key_id.clone(),
            public_key_ed25519: trimmed_key.to_owned(),
            label: clean_label,
        };
        if let Some(slot) = existing.iter_mut().find(|e| e.key_id == key_id) {
            *slot = entry.clone();
        } else {
            existing.push(entry.clone());
        }
        self.save(&existing)?;
        Ok(entry)
    }

    pub fn remove(&self, key_id: &str) -> Result<bool, String> {
        let trimmed = key_id.trim();
        if trimmed.is_empty() {
            return Err("publisher key_id must not be empty".into());
        }
        let mut existing = self.list()?;
        let before = existing.len();
        existing.retain(|e| e.key_id != trimmed);
        let removed = existing.len() != before;
        if removed {
            self.save(&existing)?;
        }
        Ok(removed)
    }

    fn save(&self, entries: &[TrustedPublisherEntry]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        let mut map: BTreeMap<String, Value> = BTreeMap::new();
        for entry in entries {
            let val = if entry.label.is_some() {
                serde_json::to_value(StoredPublisherValue {
                    public_key_ed25519: entry.public_key_ed25519.clone(),
                    label: entry.label.clone(),
                })
                .map_err(err)?
            } else {
                Value::String(entry.public_key_ed25519.clone())
            };
            map.insert(entry.key_id.clone(), val);
        }
        let raw = serde_json::to_vec_pretty(&map).map_err(err)?;
        codec::write_atomic(&self.path, &raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agipkg::keygen;

    #[test]
    fn store_adds_lists_removes_and_reads_legacy_formats() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("pub.key");
        let key_id = keygen(&key_path).unwrap();
        let pub_b64 = std::fs::read_to_string(dir.path().join("pub.pub")).unwrap();

        let store = TrustedPublisherStore::for_profile(dir.path());
        assert!(store.list().unwrap().is_empty());

        let added = store.add(&pub_b64, Some("Official CI".into())).unwrap();
        assert_eq!(added.key_id, key_id);
        assert_eq!(added.label.as_deref(), Some("Official CI"));

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], added);

        assert!(store.remove(&key_id).unwrap());
        assert!(!store.remove(&key_id).unwrap());
        assert!(store.list().unwrap().is_empty());

        // Legacy array format remains readable.
        std::fs::write(
            dir.path().join(TRUSTED_PUBLISHERS_FILE),
            serde_json::json!([pub_b64.trim()]).to_string(),
        )
        .unwrap();
        let legacy = store.list().unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].key_id, key_id);
    }
}
