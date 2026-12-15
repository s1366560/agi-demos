//! A batch can both mint and discard instance keys. Keep its entire undo
//! in one profile-owned Vault slot until publication. The empty hint on disk
//! cannot name a resource or contain a credential.

use std::collections::BTreeMap;
use std::fs;

use agistack_runtime::{collect_secret_field_names, is_valid_plugin_id};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::commit::RECOVERY_PENDING;
use super::patch::{PluginPatchOverride, ProfilePatchFile};
use super::settings::{config_secret_key, SecretVaultOp, CONFIG_SECRET_TENANT};
use crate::manager::PluginManager;

// Keep the original key and accept pending single-row removal records.
const REMOVE_UNDO: &str = "__host_cfg_remove";
const VAULT_ERROR: &str = "CONFIG_VAULT_ERROR";

#[derive(Serialize, Deserialize)]
struct RowUndo {
    row: String,
    resource: String,
    #[serde(default)]
    inserted: Option<(String, String)>,
    values: Vec<(String, Option<String>)>,
}

#[derive(Serialize, Deserialize)]
struct ProfileUndo {
    revision: u64,
    #[serde(flatten)]
    first: RowUndo,
    #[serde(default)]
    others: Vec<RowUndo>,
}

impl PluginManager {
    fn removal_owner(&self) -> Result<String, String> {
        let profile = self
            .profile_dir
            .canonicalize()
            .map_err(|_| RECOVERY_PENDING)?;
        let digest = Sha256::digest(profile.as_os_str().as_encoded_bytes());
        Ok(format!("_profile_{digest:x}"))
    }

    /// Capture every before-image before writing the first field. An
    /// interrupted rollback can safely replay all fields in the same order.
    pub(crate) async fn stage_profile_secrets(
        &self,
        next: &ProfilePatchFile,
        changes: &BTreeMap<String, Vec<SecretVaultOp>>,
    ) -> Result<(), String> {
        let mut rows = Vec::new();
        for (id, operations) in changes {
            if operations.is_empty() {
                continue;
            }
            let instance = next
                .plugins
                .get(id)
                .filter(|r| r.op.as_deref() == Some("insert"));
            let (resource, inserted) = if let Some(row) = instance {
                let inserted = if self.instance_package(id).is_none() {
                    Some((
                        row.plugin_id.clone().ok_or(RECOVERY_PENDING)?,
                        row.instance_key.clone().ok_or(RECOVERY_PENDING)?,
                    ))
                } else {
                    None
                };
                (self.resource_id_for(next, id)?, inserted)
            } else {
                // Deleted aliases are resolved from the committed profile.
                (self.resource_id(id)?, None)
            };
            let mut values = Vec::new();
            for operation in operations {
                let (key, value) = operation.parts();
                let previous = self
                    .kernel
                    .get_plugin_secret(CONFIG_SECRET_TENANT, &resource, key)
                    .await
                    .map_err(|_| VAULT_ERROR)?;
                if inserted.is_some() && previous.is_some() {
                    return Err(RECOVERY_PENDING.into());
                }
                if previous.as_deref() != value {
                    values.push((key.to_owned(), previous));
                }
            }
            if !values.is_empty() {
                rows.push(RowUndo {
                    row: id.clone(),
                    resource,
                    inserted,
                    values,
                });
            }
        }
        let mut rows = rows.into_iter();
        let Some(first) = rows.next() else {
            return Ok(());
        };
        let undo = ProfileUndo {
            revision: next.revision,
            first,
            others: rows.collect(),
        };
        let encoded = serde_json::to_string(&undo).map_err(|_| VAULT_ERROR)?;
        ProfilePatchFile::write_bytes(&self.patch_path.with_extension("cleanup"), &[])
            .map_err(|_| "CONFIG_SAVE_FAILED")?;
        self.write_resource_secret(&self.removal_owner()?, REMOVE_UNDO, Some(&encoded))
            .await?;
        for row in std::iter::once(&undo.first).chain(&undo.others) {
            for op in &changes[&row.row] {
                let (key, value) = op.parts();
                if row.values.iter().any(|(k, _)| k == key) {
                    self.write_resource_secret(&row.resource, key, value)
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Even the Vault record is checked against the profile and manifest.
    /// A never-published insert may only delete its own freshly minted keys.
    fn verify_undo(&self, row: &RowUndo) -> Result<(), String> {
        let (resource, manifest_id) = match &row.inserted {
            Some((package, key)) => {
                if self.manifest_for(&row.row).is_some()
                    || row.values.iter().any(|(_, v)| v.is_some())
                {
                    return Err(RECOVERY_PENDING.into());
                }
                let mut patch = ProfilePatchFile::default();
                patch.plugins.insert(
                    row.row.clone(),
                    PluginPatchOverride {
                        op: Some("insert".into()),
                        plugin_id: Some(package.clone()),
                        instance_key: Some(key.clone()),
                        ..Default::default()
                    },
                );
                patch.validate_supported().map_err(|_| RECOVERY_PENDING)?;
                (self.resource_id_for(&patch, &row.row)?, package)
            }
            None => (self.resource_id(&row.row)?, &row.row),
        };
        let manifest = self.manifest_for(manifest_id).ok_or(RECOVERY_PENDING)?;
        let fields = collect_secret_field_names(&manifest);
        if !is_valid_plugin_id(&row.row)
            || resource != row.resource
            || !row
                .values
                .iter()
                .all(|(key, _)| fields.iter().any(|field| config_secret_key(field) == *key))
        {
            return Err(RECOVERY_PENDING.into());
        }
        Ok(())
    }

    pub(crate) async fn recover_row_removal(&self) -> Result<(), String> {
        let marker = self.patch_path.with_extension("cleanup");
        match fs::symlink_metadata(&marker) {
            Ok(meta) if meta.is_file() && meta.len() == 0 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            _ => return Err(RECOVERY_PENDING.into()),
        }
        let owner = self.removal_owner()?;
        let encoded = self
            .kernel
            .get_plugin_secret(CONFIG_SECRET_TENANT, &owner, REMOVE_UNDO)
            .await
            .map_err(|_| RECOVERY_PENDING)?;
        if let Some(raw) = encoded {
            let undo: ProfileUndo = serde_json::from_str(&raw).map_err(|_| RECOVERY_PENDING)?;
            let current = self.patch_revision()?;
            if current.checked_add(1) == Some(undo.revision) {
                let rows = std::iter::once(&undo.first).chain(&undo.others);
                for row in rows.clone() {
                    self.verify_undo(row)?;
                }
                for row in rows {
                    for (key, value) in &row.values {
                        self.write_resource_secret(&row.resource, key, value.as_deref())
                            .await
                            .map_err(|_| RECOVERY_PENDING)?;
                    }
                }
            } else if current != undo.revision {
                return Err(RECOVERY_PENDING.into());
            }
            self.write_resource_secret(&owner, REMOVE_UNDO, None)
                .await
                .map_err(|_| RECOVERY_PENDING)?;
        }
        fs::remove_file(marker).map_err(|_| RECOVERY_PENDING.into())
    }
}
