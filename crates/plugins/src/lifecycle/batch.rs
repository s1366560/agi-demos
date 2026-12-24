//! A profile transaction publishes one secret-free patch and one staged runtime.
mod plan;

use std::collections::{BTreeMap, BTreeSet};

use agistack_runtime::validate_json_schema;
use serde_json::{json, Value};

use self::plan::BatchPlan;
use super::permissions::validate_grants;
use super::staged::StagedLifecycle;
use crate::config::commit::{CONFLICT, RECOVERY_PENDING};
use crate::config::patch::ProfilePatchFile;
use crate::config::settings::SecretVaultOp;
use crate::manager::{PluginManager, PluginRowChange};

const INVALID_CONFIG: &str = "plugin_manager/invalid_config";

struct Mount {
    row: String,
    config: Value,
    grants: Vec<String>,
    update_live: Option<u64>,
}

struct PreparedBatch {
    mounts: Vec<Mount>,
    secrets: BTreeMap<String, Vec<SecretVaultOp>>,
}

impl PluginManager {
    /// Compatibility entry point for explicit row enable/disable requests.
    pub async fn toggle_plugins_at_revision(
        &self,
        changes: Vec<(String, bool)>,
        expected_patch_revision: u64,
    ) -> Result<u64, String> {
        self.apply_profile_patch_at_revision(
            changes
                .into_iter()
                .map(|(row_id, enabled)| PluginRowChange {
                    row_id,
                    enabled: Some(enabled),
                    ..Default::default()
                })
                .collect(),
            expected_patch_revision,
        )
        .await
    }

    /// Commit a complete set of row edits against one profile revision.
    /// The per-row expected revision applies only to configuration changes.
    pub async fn apply_profile_patch_at_revision(
        &self,
        changes: Vec<PluginRowChange>,
        expected_patch_revision: u64,
    ) -> Result<u64, String> {
        let serial = self.lock_profile().await?;
        let mut tx = self.begin_patch(Some(expected_patch_revision))?;
        let plan = self.plan_batch(&mut tx.next, &changes)?;
        let prepared = Box::pin(self.prepare_batch(&mut tx.next, &plan, &changes)).await?;
        let revision = tx.next.revision;
        let registry = self.runtime().plugin_registry();
        let mut desktop_revoked = BTreeSet::new();
        for row in &changes {
            let id = &row.row_id;
            if !registry.is_active(id) {
                continue;
            }
            let disabling = row.enabled == Some(false) || plan.removed.contains(id);
            let prev_grants = self.kernel.permissions().plugin_grants(id);
            let revoking_grant = row
                .granted_permissions
                .as_ref()
                .is_some_and(|next_grants| super::is_revoking_grants(&prev_grants, next_grants));
            if !(disabling || revoking_grant) {
                continue;
            }
            let targets = if revoking_grant {
                registry.teardown_order(id)
            } else {
                vec![id.clone()]
            };
            for target in targets {
                let extra = if target == *id {
                    prev_grants.as_slice()
                } else {
                    &[]
                };
                let has_desktop = plan
                    .manifests
                    .get(&target)
                    .is_some_and(super::manifest_declares_desktop_capabilities)
                    || self.has_desktop_capabilities(&target, extra);
                if has_desktop {
                    desktop_revoked.insert(target);
                }
            }
        }
        let desktop_revoked: Vec<String> = desktop_revoked.into_iter().collect();
        let mut change = self.stage_lifecycle(
            changes
                .iter()
                .map(|row| row.row_id.as_str())
                .chain(plan.stop.iter().map(String::as_str)),
        )?;
        let notify = change
            .view()
            .run(async {
                let mut leases = None;
                let result = async {
                    Box::pin(self.mount_batch(&mut change, &tx.next, &plan, prepared.mounts))
                        .await?;
                    self.stage_profile_secrets(&tx.next, &prepared.secrets)
                        .await?;
                    let affected = changes.iter().filter(|row| {
                        row.enabled == Some(false)
                            || row.granted_permissions.is_some()
                            || plan.removed.contains(&row.row_id)
                    });
                    leases = self.stage_ui_revocation(affected.map(|row| row.row_id.as_str()))?;
                    self.publish_patch(tx)
                }
                .await;
                if let Err(error) = result {
                    change.rollback().await;
                    self.recover_row_removal().await?;
                    if changes.iter().all(|row| row.granted_permissions.is_none()) {
                        self.restore_ui_revocation(leases, &error)?;
                    }
                    return Err(error);
                }
                Ok::<_, String>(change.commit())
            })
            .await?;
        self.forget_removed(&plan.removed);
        self.revoke_desktop_leases_if_applicable(&desktop_revoked)
            .await;
        let cleanup = self.recover_row_removal().await;
        self.logs.record(
            "info",
            "lifecycle",
            None,
            None,
            format!("Applied {} profile row changes", changes.len()),
            json!({"revision":revision, "started":plan.start, "stopped":plan.stop}),
        );
        drop(serial);
        notify.await;
        cleanup?;
        Ok(revision)
    }

    /// Resolve secrets in the target namespace. Do not look up an inserted
    /// row under its alias: that would leak credentials across incarnations.
    async fn prepare_batch(
        &self,
        next: &mut ProfilePatchFile,
        plan: &BatchPlan,
        changes: &[PluginRowChange],
    ) -> Result<PreparedBatch, String> {
        let mut secrets = BTreeMap::new();
        let mut configs = BTreeMap::new();
        let mut grants = BTreeMap::new();
        let mut recovered = BTreeSet::new();
        for row in changes {
            let id = &row.row_id;
            let manifest = &plan.manifests[id];
            if !plan.inserted.contains(id) && (row.config.is_some() || plan.removed.contains(id)) {
                self.recover_config(manifest).await?;
                recovered.insert(id);
            }
            if let Some(config) = &row.config {
                let resource = self.resource_id_for(next, id)?;
                let prepared = self
                    .prepare_config(manifest, &resource, config.clone())
                    .await
                    .map_err(|error| match error.as_str() {
                        "CONFIG_VAULT_ERROR" | RECOVERY_PENDING => error,
                        _ => INVALID_CONFIG.into(),
                    })?;
                next.set_config(id, prepared.persisted, &prepared.defaults);
                secrets.insert(id.clone(), prepared.operations);
                configs.insert(id, (prepared.candidate, prepared.previous_live));
            }
            if let Some(requested) = &row.granted_permissions {
                grants.insert(id, requested.clone());
            }
            if plan.removed.contains(id) {
                let deletes = self
                    .config_secret_keys(manifest)
                    .into_iter()
                    .map(SecretVaultOp::Delete)
                    .collect();
                secrets.insert(id.clone(), deletes);
            }
        }
        self.validate_instances(next)?;
        let mut mounts = Vec::new();
        for id in &plan.start {
            let manifest = &plan.manifests[id];
            if !plan.inserted.contains(id) && !recovered.contains(id) {
                self.recover_config(manifest).await?;
            }
            let active = self.runtime().plugin_registry().is_active(id);
            let grants = grants.remove(id).unwrap_or_else(|| {
                if active {
                    self.kernel.permissions().plugin_grants(id)
                } else {
                    next.granted_permissions_for(id, &manifest.permissions.required)
                }
            });
            validate_grants(manifest, &grants)?;
            let (config, update_live) = if let Some(prepared) = configs.remove(id) {
                prepared
            } else {
                let mut config =
                    next.config_for(id, &self.kernel.effective_settings(manifest).defaults);
                if active {
                    if let Some(live) = self.runtime().settings().get_raw(&format!("plugin:{id}")) {
                        config = live;
                    }
                } else if !plan.inserted.contains(id) {
                    self.hydrate_config_secrets(id, manifest, &mut config).await;
                }
                if let Some(schema) = &self.kernel.effective_settings(manifest).schema {
                    validate_json_schema(schema, &config, "$").map_err(|_| INVALID_CONFIG)?;
                }
                (config, None)
            };
            mounts.push(Mount {
                row: id.clone(),
                config,
                grants,
                update_live,
            });
        }
        Ok(PreparedBatch { mounts, secrets })
    }

    async fn mount_batch(
        &self,
        change: &mut StagedLifecycle<'_>,
        next: &ProfilePatchFile,
        plan: &BatchPlan,
        mounts: Vec<Mount>,
    ) -> Result<(), String> {
        for id in &plan.stop {
            let unloaded = self
                .kernel
                .unload_plugin(id, false)
                .await
                .map_err(|e| e.to_string())?;
            if unloaded.is_empty() {
                return Err(RECOVERY_PENDING.into());
            }
        }
        for id in &plan.removed {
            self.kernel.permissions().revoke_plugin_grants(id);
        }
        for mount in mounts {
            let id = mount.row;
            self.activate_patch_candidate(
                &plan.manifests[&id],
                next,
                mount.config.clone(),
                mount.grants,
            )
            .await?;
            // Carry over scoped overrides and the old live revision. Commit
            // changed values only on the replacement instance's private cell.
            change.restore_live(std::slice::from_ref(&id))?;
            if let Some(previous) = mount.update_live {
                let ns = format!("plugin:{id}");
                self.runtime()
                    .settings()
                    .update_checked(&ns, mount.config, Some(previous))
                    .map_err(|e| {
                        if e.starts_with("settings revision conflict") {
                            CONFLICT
                        } else {
                            INVALID_CONFIG
                        }
                    })?;
            }
        }
        Ok(())
    }

    fn forget_removed(&self, removed: &BTreeSet<String>) {
        if !removed.is_empty() {
            if let Ok(mut tracked) = self.cascade_disabled_dependents.write() {
                tracked.retain(|root, dependents| {
                    dependents.retain(|id| !removed.contains(id));
                    !removed.contains(root) && !dependents.is_empty()
                });
            }
        }
    }
}
