//! Additional rows use the original package, but receive their own
//! runtime identity and private storage. A package ID can never be a row alias.
use std::collections::BTreeMap;

use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
use sha2::{Digest, Sha256};

use super::permissions::validate_grants;
use crate::config::patch::ProfilePatchFile;
use crate::manager::{PluginManager, PluginRowChange, PluginRowOp};

const INVALID: &str = "plugin_manager/invalid_instance_row";
const CONFLICT: &str = "plugin_manager/row_conflict";

impl ProfilePatchFile {
    pub(crate) fn instances(&self) -> impl Iterator<Item = (&str, &str)> {
        self.plugins.iter().filter_map(|(id, row)| {
            if row.op.as_deref() != Some("insert") {
                return None;
            }
            Some((id.as_str(), row.plugin_id.as_deref()?))
        })
    }
}

impl PluginManager {
    /// Look up the source without dereferencing other aliases or consulting
    /// an untrusted disk package for the implementation of a packaged row.
    pub(crate) fn instance_package(&self, id: &str) -> Option<String> {
        let patch = self.patch.read().ok()?;
        let row = patch.plugins.get(id)?;
        if row.op.as_deref() != Some("insert") {
            return None;
        }
        row.plugin_id.clone()
    }

    pub(crate) fn resource_id(&self, id: &str) -> Result<String, String> {
        let patch = self.patch.read().map_err(|_| INVALID)?;
        self.resource_id_for(&patch, id)
    }

    pub(crate) fn resource_id_for(
        &self,
        patch: &ProfilePatchFile,
        id: &str,
    ) -> Result<String, String> {
        let Some(row) = patch
            .plugins
            .get(id)
            .filter(|r| r.op.as_deref() == Some("insert"))
        else {
            return Ok(id.into());
        };
        let package = row.plugin_id.as_deref().ok_or(INVALID)?;
        // '_' cannot begin a manifest ID. A fresh row UUID prevents an ID
        // reused after deletion from recovering the old row's credentials.
        let key = serde_json::to_vec(&(&self.profile_name, package, id, &row.instance_key))
            .map_err(|_| INVALID)?;
        Ok(format!("_row_{:x}", Sha256::digest(key)))
    }

    pub(crate) fn validate_instances(&self, patch: &ProfilePatchFile) -> Result<(), String> {
        for (id, package) in patch.instances() {
            let row = &patch.plugins[id];
            let factory = {
                let factories = self.native_factories.read().map_err(|_| INVALID)?;
                if factories.contains_key(id) {
                    return Err(CONFLICT.into());
                }
                factories.get(package).cloned()
            };
            let disk = {
                let packages = self.packages.read().map_err(|_| INVALID)?;
                if packages.contains_key(id) {
                    return Err(CONFLICT.into());
                }
                packages.get(package).map(|p| p.manifest.clone())
            };
            let manifest = match (factory.map(|f| f.manifest()), disk, row.source.as_deref()) {
                (Some(m), None, None) if m.runtime.kind == PluginRuntimeKind::NativeModule => m,
                (None, Some(m), Some("installed"))
                    if m.runtime.kind != PluginRuntimeKind::NativeModule =>
                {
                    m
                }
                (Some(_), Some(_), _) => return Err(CONFLICT.into()),
                _ => return Err(INVALID.into()),
            };
            if manifest.id != package || !manifest.multi_instance || manifest.validate().is_err() {
                return Err(INVALID.into());
            }
            if let Some(grants) = &row.granted_permissions {
                validate_grants(&manifest, grants)?;
            }
            // Never take ownership of a different tenant's saved credentials.
            if let Some(config) = &row.config {
                for path in manifest.settings.effective_secret_fields() {
                    if crate::config::settings::get_json_path(config, &path).is_some_and(|v| {
                        !v.is_null() && v.as_str() != Some("") && v.as_str() != Some("[REDACTED]")
                    }) {
                        return Err(INVALID.into());
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn native_manifests(&self) -> BTreeMap<String, PluginManifestV2> {
        let mut manifests: BTreeMap<_, _> = self
            .native_factories
            .read()
            .map(|factories| {
                factories
                    .iter()
                    .map(|(id, f)| (id.clone(), f.manifest()))
                    .collect()
            })
            .unwrap_or_default();
        if let Ok(patch) = self.patch.read() {
            for (id, package) in patch.instances() {
                if patch.plugins[id].source.is_some() {
                    continue;
                }
                if let Some(mut manifest) = manifests.get(package).cloned() {
                    manifest.id = id.to_owned();
                    manifests.entry(id.into()).or_insert(manifest);
                }
            }
        }
        manifests
    }

    /// Create a disabled row first so configuration and grants can be prepared
    /// without executing a plugin with the source package's saved settings.
    pub async fn insert_plugin_row_at_revision(
        &self,
        plugin_id: &str,
        row_id: &str,
        expected_patch_revision: u64,
    ) -> Result<u64, String> {
        self.apply_profile_patch_at_revision(
            vec![PluginRowChange {
                op: PluginRowOp::Insert,
                row_id: row_id.into(),
                plugin_id: Some(plugin_id.into()),
                ..Default::default()
            }],
            expected_patch_revision,
        )
        .await
    }

    /// Removal never cascades into an unrelated plugin.
    pub async fn remove_plugin_row_at_revision(
        &self,
        row_id: &str,
        expected_patch_revision: u64,
    ) -> Result<u64, String> {
        self.apply_profile_patch_at_revision(
            vec![PluginRowChange {
                op: PluginRowOp::Remove,
                row_id: row_id.into(),
                ..Default::default()
            }],
            expected_patch_revision,
        )
        .await
    }
}
