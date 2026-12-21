//! Durable, secret-free profile patch. Reading v1 performs an in-memory upgrade
//! only. Keep the existing Rust `plugins` field while using `rows` on disk.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) const INVALID: &str = "plugin_manager/invalid_profile_patch";
const UNSUPPORTED: &str = "plugin_manager/unsupported_profile_patch";

/// Bundles are ordered, declarative enablement defaults, never sources of
/// executable paths, extra grants, or credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleSelection {
    pub id: String,
    pub rows: BTreeMap<String, BundleToggle>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleToggle {
    pub enabled: bool,
}

/// Minimal user departure patch persisted per profile in `profile.patch.yaml`
/// (inspired by DeepSeek Harness layered `cordis.patch.yml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginPatchOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted_permissions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_key: Option<String>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "WirePatch")]
pub struct ProfilePatchFile {
    pub version: u32,
    pub revision: u64,
    pub bundles: Vec<Value>,
    #[serde(rename = "rows")]
    pub plugins: BTreeMap<String, PluginPatchOverride>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cascade_disabled_dependents: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct WirePatch {
    version: Option<u32>,
    revision: Option<u64>,
    bundles: Option<Vec<Value>>,
    plugins: Option<BTreeMap<String, PluginPatchOverride>>,
    rows: Option<BTreeMap<String, PluginPatchOverride>>,
    #[serde(default)]
    cascade_disabled_dependents: Option<BTreeMap<String, Vec<String>>>,
    #[serde(flatten)]
    extensions: BTreeMap<String, Value>,
}

impl TryFrom<WirePatch> for ProfilePatchFile {
    type Error = &'static str;

    fn try_from(raw: WirePatch) -> Result<Self, Self::Error> {
        let (revision, plugins) = match raw.version.unwrap_or(1) {
            1 if raw.rows.is_none() && raw.revision.is_none() && raw.bundles.is_none() => {
                (0, raw.plugins.unwrap_or_default())
            }
            2 if raw.plugins.is_none() => {
                (raw.revision.ok_or(INVALID)?, raw.rows.unwrap_or_default())
            }
            _ => return Err(INVALID),
        };
        Ok(Self {
            version: 2,
            revision,
            plugins,
            bundles: raw.bundles.unwrap_or_default(),
            cascade_disabled_dependents: raw.cascade_disabled_dependents.unwrap_or_default(),
            extensions: raw.extensions,
        })
    }
}

impl Default for ProfilePatchFile {
    fn default() -> Self {
        Self {
            version: 2,
            revision: 0,
            bundles: Vec::new(),
            plugins: BTreeMap::new(),
            cascade_disabled_dependents: BTreeMap::new(),
            extensions: BTreeMap::new(),
        }
    }
}

impl ProfilePatchFile {
    /// Retain the infallible compatibility entry point. An invalid file is
    /// represented by an unusable version so it cannot be mounted or saved.
    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_else(|_| Self {
            version: 0,
            ..Self::default()
        })
    }

    pub fn try_load(path: &Path) -> Result<Self, String> {
        let bytes = Self::read_bytes(path)?;
        Self::from_bytes(bytes.as_deref())
    }

    pub(super) fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err("CONFIG_SAVE_FAILED".into()),
        }
    }

    pub(super) fn from_bytes(bytes: Option<&[u8]>) -> Result<Self, String> {
        let Some(bytes) = bytes else {
            return Ok(Self::default());
        };
        // Parsing the YAML mapping first rejects duplicate row IDs. A direct
        // BTreeMap deserializer would silently keep the last occurrence.
        let value: serde_yaml::Value = serde_yaml::from_slice(bytes).map_err(|_| INVALID)?;
        serde_yaml::from_value(value).map_err(|_| INVALID.into())
    }

    fn bundle_default(&self, id: &str, default: bool) -> bool {
        self.bundles
            .iter()
            .rev()
            .find_map(|bundle| bundle.get("rows")?.get(id)?.get("enabled")?.as_bool())
            .unwrap_or(default)
    }

    /// Reject unsupported patch operations before activating any row.
    pub(crate) fn validate_supported(&self) -> Result<(), String> {
        if self.version != 2 {
            return Err(INVALID.into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for raw in &self.bundles {
            let selection: BundleSelection =
                serde_json::from_value(raw.clone()).map_err(|_| UNSUPPORTED)?;
            if !agistack_runtime::is_valid_plugin_id(&selection.id)
                || !seen.insert(selection.id)
                || selection.rows.is_empty()
                || selection
                    .rows
                    .keys()
                    .any(|id| !agistack_runtime::is_valid_plugin_id(id))
            {
                return Err(INVALID.into());
            }
        }
        if self
            .plugins
            .iter()
            .any(|(id, row)| match row.op.as_deref() {
                Some("insert") => {
                    !agistack_runtime::is_valid_plugin_id(id)
                        || row.plugin_id.as_ref().is_none_or(|plugin| {
                            plugin == id || !agistack_runtime::is_valid_plugin_id(plugin)
                        })
                        || row
                            .instance_key
                            .as_deref()
                            .is_none_or(|key| uuid::Uuid::parse_str(key).is_err())
                        || row
                            .source
                            .as_deref()
                            .is_some_and(|source| source != "installed")
                        || !row.extensions.is_empty()
                }
                None | Some("patch" | "update") => {
                    row.plugin_id.as_ref().is_some_and(|plugin| plugin != id)
                        || row.instance_key.is_some()
                }
                _ => true,
            })
        {
            return Err(UNSUPPORTED.into());
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate_supported()?;
        let body = serde_yaml::to_string(self).map_err(|_| "encode profile settings")?;
        Self::write_bytes(path, body.as_bytes())
    }

    pub(super) fn write_bytes(path: &Path, body: &[u8]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        // Publish only complete snapshots in the same directory and filesystem.
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = std::fs::File::create_new(&tmp).map_err(|_| "prepare profile settings")?;
        let publish = || -> std::io::Result<()> {
            use std::io::Write;
            file.write_all(body)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)
        };
        if publish().is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err("publish profile settings".into());
        }
        Ok(())
    }

    pub(crate) fn config_revision(&self, id: &str) -> u64 {
        self.plugins
            .get(id)
            .and_then(|v| v.config_revision)
            .unwrap_or(1)
    }

    pub fn is_enabled(&self, plugin_id: &str, default_enabled: bool) -> bool {
        let row = self.plugins.get(plugin_id);
        row.and_then(|o| o.enabled).unwrap_or_else(|| {
            // A profile's packaged defaults do not opt in extra instances.
            let inserted = row.is_some_and(|r| r.op.as_deref() == Some("insert"));
            self.bundle_default(plugin_id, default_enabled && !inserted)
        })
    }

    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool, default_enabled: bool) {
        let default_enabled = self.bundle_default(plugin_id, default_enabled);
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if entry.op.as_deref() != Some("insert") && enabled == default_enabled {
            entry.enabled = None;
        } else {
            entry.enabled = Some(enabled);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn set_config(&mut self, plugin_id: &str, config: Value, default_config: &Value) {
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if &config == default_config {
            entry.config = None;
        } else {
            entry.config = Some(config);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn config_for(&self, plugin_id: &str, default_config: &Value) -> Value {
        match self.plugins.get(plugin_id).and_then(|o| o.config.as_ref()) {
            Some(saved) if default_config.is_object() && saved.is_object() => {
                let mut merged = default_config.clone();
                agistack_runtime::merge_json_overlay(&mut merged, saved);
                merged
            }
            Some(saved) => saved.clone(),
            None => default_config.clone(),
        }
    }

    pub fn set_granted_permissions(
        &mut self,
        plugin_id: &str,
        grants: Vec<String>,
        default_grants: &[String],
    ) {
        let entry = self.plugins.entry(plugin_id.to_string()).or_default();
        if grants == default_grants {
            entry.granted_permissions = None;
        } else {
            entry.granted_permissions = Some(grants);
        }
        self.prune_if_empty(plugin_id);
    }

    pub fn granted_permissions_for(
        &self,
        plugin_id: &str,
        default_grants: &[String],
    ) -> Vec<String> {
        self.plugins
            .get(plugin_id)
            .and_then(|o| o.granted_permissions.clone())
            .unwrap_or_else(|| default_grants.to_vec())
    }

    pub fn remove_plugin(&mut self, plugin_id: &str) {
        self.plugins.remove(plugin_id);
        self.cascade_disabled_dependents.remove(plugin_id);
        self.cascade_disabled_dependents.retain(|_, deps| {
            deps.retain(|id| id != plugin_id);
            !deps.is_empty()
        });
    }

    fn prune_if_empty(&mut self, plugin_id: &str) {
        if self.plugins.get(plugin_id) == Some(&PluginPatchOverride::default()) {
            self.plugins.remove(plugin_id);
        }
    }
}
