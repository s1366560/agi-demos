//! A settings save writes a Vault-only rollback record before changing secrets.
//! Publication of the secret-free patch revision commits the corresponding
//! values. Recovery runs under the same lock before remount, read or next save.
use agistack_runtime::{collect_secret_field_names, PluginManifestV2};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::settings::{config_secret_key, SecretVaultOp, CONFIG_SECRET_TENANT};
use crate::config::transaction::PatchTransaction;
use crate::manager::PluginManager;

pub(crate) const CONFLICT: &str = "CONFIG_CONFLICT";
pub(crate) const RECOVERY_PENDING: &str = "CONFIG_RECOVERY_PENDING";
const VAULT_ERROR: &str = "CONFIG_VAULT_ERROR";

#[derive(Serialize, Deserialize)]
struct Rollback {
    revision: u64,
    values: Vec<(String, Option<String>)>,
}

pub(crate) struct ConfigCommit<'a> {
    pub tx: PatchTransaction,
    pub plugin_id: &'a str,
    pub candidate: &'a Value,
    pub persisted: Value,
    pub defaults: Value,
    pub previous_revision: u64,
    pub previous_live: Option<u64>,
    pub operations: Vec<SecretVaultOp>,
}

impl PluginManager {
    fn rollback_key(&self) -> String {
        let digest = Sha256::digest(self.profile_name.as_bytes());
        format!("__host_cfg_undo_{digest:x}")
    }

    pub(crate) fn config_revision(&self, id: &str) -> Result<u64, String> {
        self.patch
            .read()
            .map(|patch| patch.config_revision(id))
            .map_err(|_| RECOVERY_PENDING.into())
    }

    async fn write_secret(&self, id: &str, key: &str, value: Option<&str>) -> Result<(), String> {
        self.write_resource_secret(&self.resource_id(id)?, key, value)
            .await
    }

    pub(super) async fn write_resource_secret(
        &self,
        resource: &str,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), String> {
        let result = match value {
            Some(value) => {
                self.kernel
                    .set_plugin_secret(CONFIG_SECRET_TENANT, resource, key, value)
                    .await
            }
            None => self
                .kernel
                .delete_plugin_secret(CONFIG_SECRET_TENANT, resource, key)
                .await
                .map(|_| ()),
        };
        result.map_err(|_| VAULT_ERROR.into())
    }

    pub(crate) async fn recover_config(&self, manifest: &PluginManifestV2) -> Result<(), String> {
        let fields = collect_secret_field_names(manifest);
        if fields.is_empty() || self.kernel.secret_port().is_none() {
            return Ok(());
        }
        let id = &manifest.id;
        let backup_key = self.rollback_key();
        let Some(json) = self
            .kernel
            .get_plugin_secret(CONFIG_SECRET_TENANT, &self.resource_id(id)?, &backup_key)
            .await
            .map_err(|_| VAULT_ERROR)?
        else {
            return Ok(());
        };
        let record: Rollback = serde_json::from_str(&json).map_err(|_| RECOVERY_PENDING)?;
        let revision = self.config_revision(id)?;
        if revision == record.revision {
            for (key, old) in &record.values {
                if !fields.iter().any(|field| config_secret_key(field) == *key) {
                    return Err(RECOVERY_PENDING.into());
                }
                self.write_secret(id, key, old.as_deref())
                    .await
                    .map_err(|_| RECOVERY_PENDING)?;
            }
        } else if revision != record.revision.saturating_add(1) {
            return Err(RECOVERY_PENDING.into());
        }
        self.write_secret(id, &backup_key, None)
            .await
            .map_err(|_| RECOVERY_PENDING.into())
    }

    async fn stage_secrets(&self, commit: &ConfigCommit<'_>) -> Result<(), String> {
        let mut values = Vec::new();
        for op in &commit.operations {
            let (key, _) = op.parts();
            let previous = self
                .kernel
                .get_plugin_secret(
                    CONFIG_SECRET_TENANT,
                    &self.resource_id(commit.plugin_id)?,
                    key,
                )
                .await
                .map_err(|_| VAULT_ERROR)?;
            values.push((key.to_owned(), previous));
        }
        let rollback = serde_json::to_string(&Rollback {
            revision: commit.previous_revision,
            values,
        })
        .map_err(|_| VAULT_ERROR)?;
        self.write_secret(commit.plugin_id, &self.rollback_key(), Some(&rollback))
            .await?;
        for op in &commit.operations {
            let (key, next) = op.parts();
            self.write_secret(commit.plugin_id, key, next).await?;
        }
        Ok(())
    }

    pub(crate) async fn commit_config(
        &self,
        manifest: &PluginManifestV2,
        commit: ConfigCommit<'_>,
    ) -> Result<u64, String> {
        if commit.operations.is_empty() {
            return self.publish_config(commit);
        }
        let result = match self.stage_secrets(&commit).await {
            Ok(()) => self.publish_config(commit),
            Err(error) => Err(error),
        };
        if self.patch_path.with_extension("rollback").exists() {
            return Err(RECOVERY_PENDING.into());
        }
        // A failed compensation leaves the durable undo record for the next
        // access. Never surface the old credentials or backend exception.
        self.recover_config(manifest)
            .await
            .map_err(|_| RECOVERY_PENDING)?;
        result
    }

    fn publish_config(&self, mut commit: ConfigCommit<'_>) -> Result<u64, String> {
        let id = commit.plugin_id;
        let ns = format!("plugin:{id}");
        let settings = self.kernel.context().settings();
        if self.config_revision(id)? != commit.previous_revision
            || settings.revision(&ns) != commit.previous_live
        {
            return Err(CONFLICT.into());
        }
        let revision = commit.previous_revision.checked_add(1).ok_or(CONFLICT)?;
        let next = &mut commit.tx.next;
        next.set_config(id, commit.persisted, &commit.defaults);
        next.plugins
            .entry(id.to_string())
            .or_default()
            .config_revision = Some(revision);
        self.publish_patch_with(commit.tx, || {
            if let Some(live) = commit.previous_live {
                settings
                    .update_checked(&ns, commit.candidate.clone(), Some(live))
                    .map_err(|error| {
                        if error.starts_with("settings revision conflict") {
                            CONFLICT
                        } else {
                            "CONFIG_APPLY_FAILED"
                        }
                    })?;
            }
            Ok(())
        })?;
        if commit.previous_live.is_some()
            && settings.get_raw(&ns).as_ref() != Some(commit.candidate)
        {
            return Err(RECOVERY_PENDING.into());
        }
        Ok(revision)
    }
}
