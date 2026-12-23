//! Apply staged grants to an activation before committing the profile.
//! Explicit legacy revocations retain their original fail-closed semantics.
use std::collections::BTreeSet;

use agistack_runtime::{manifest::PERM_UI_NOTIFY, FiberState, PluginManifestV2};
use serde_json::json;

use crate::fiber_bridge::PluginPermissionsUpdateResult;
use crate::manager::PluginManager;
use crate::manifest::CompatibilityState;

fn only_notification_changed(before: &[String], after: &[String]) -> bool {
    let before: BTreeSet<_> = before.iter().map(String::as_str).collect();
    let after: BTreeSet<_> = after.iter().map(String::as_str).collect();
    before
        .symmetric_difference(&after)
        .copied()
        .eq([PERM_UI_NOTIFY])
}

impl PluginManager {
    pub async fn update_plugin_permissions(
        &self,
        plugin_id: &str,
        grants: Vec<String>,
    ) -> Result<PluginPermissionsUpdateResult, String> {
        self.update_plugin_permissions_at_revision(plugin_id, grants, None)
            .await
    }

    pub async fn update_plugin_permissions_at_revision(
        &self,
        plugin_id: &str,
        grants: Vec<String>,
        expected_patch_revision: Option<u64>,
    ) -> Result<PluginPermissionsUpdateResult, String> {
        let serial = self.lock_profile().await?;
        let mut tx = self.begin_patch(expected_patch_revision)?;
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        validate_grants(&manifest, &grants)?;
        let previous = tx
            .next
            .granted_permissions_for(plugin_id, &manifest.permissions.required);
        tx.next
            .set_granted_permissions(plugin_id, grants.clone(), &manifest.permissions.required);

        let state = self.runtime().fiber_info(plugin_id).map(|f| f.state);
        let was_active = state == Some(FiberState::Active);
        let live = self.kernel.permissions().plugin_grants(plugin_id);
        // The notification policy is read live, even by pinned UI leases. A
        // mixed change or a divergent live authority still takes the full path.
        let notification_only = manifest.ui.notifications.is_some()
            && only_notification_changed(&previous, &grants)
            && (!was_active || only_notification_changed(&live, &grants));
        let retry_failed = !notification_only
            && state == Some(FiberState::Failed)
            && tx
                .next
                .is_enabled(plugin_id, self.is_default_enabled(plugin_id))
            && self.evaluate_manifest_compat(&manifest).state != CompatibilityState::Incompatible
            && manifest
                .required_dependency_targets()
                .iter()
                .all(|target| self.kernel.is_dependency_satisfied(target));
        let reloaded = (was_active && !notification_only) || retry_failed;
        let affected = if was_active && reloaded {
            self.runtime().plugin_registry().teardown_order(plugin_id)
        } else if retry_failed {
            self.tracked_dependents(plugin_id)
        } else {
            Vec::new()
        };
        let revoking = !notification_only && super::is_revoking_grants(&live, &grants);
        let revoked = if revoking {
            self.runtime().plugin_registry().teardown_order(plugin_id)
        } else {
            Vec::new()
        };
        let desktop_revoked: Vec<String> = if was_active && revoking {
            revoked
                .iter()
                .filter(|id| {
                    if id.as_str() == plugin_id {
                        self.has_desktop_capabilities(id, &live)
                    } else {
                        self.has_desktop_capabilities(id, &[])
                    }
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut change = self.stage_lifecycle(
            std::iter::once(plugin_id).chain(affected.iter().map(String::as_str)),
        )?;
        let (notify, result) = change
            .view()
            .run(async {
                if reloaded {
                    let mut unloaded = Vec::new();
                    self.recover_config(&manifest).await?;
                    let deps = if was_active {
                        unloaded = self
                            .kernel
                            .unload_plugin(plugin_id, true)
                            .await
                            .map_err(|e| e.to_string())?;
                        unloaded
                            .iter()
                            .rev()
                            .filter(|id| id.as_str() != plugin_id)
                            .cloned()
                            .collect()
                    } else {
                        affected
                    };
                    if let Err(error) = self
                        .activate_with_grants(plugin_id, Some(grants.clone()))
                        .await
                    {
                        let revoking = manifest
                            .permissions
                            .required
                            .iter()
                            .any(|needed| !grants.contains(needed));
                        if was_active && revoking && expected_patch_revision.is_none() {
                            // Existing callers use revocation to disable capabilities
                            // even if the plugin cannot run with the reduced grant set.
                            if let Err(save_error) = self
                                .revoke_ui_leases(plugin_id)
                                .and_then(|()| self.publish_patch(tx))
                            {
                                change.rollback().await;
                                return Err(save_error);
                            }
                            self.kernel
                                .permissions()
                                .set_plugin_grants(plugin_id, grants);
                            self.track_dependents(plugin_id, deps);
                            let message = format!(
                                "permissions saved, but plugin '{plugin_id}' failed to \
                         re-activate under new grants: {error}"
                            );
                            return Ok((change.commit(), Err(message)));
                        }
                        change.rollback().await;
                        return Err(error);
                    }
                    let mut activated = vec![plugin_id.to_string()];
                    if let Err(error) = self
                        .reactivate_dependents_topologically(&deps, &mut activated)
                        .await
                        .and_then(|_| change.restore_live(&unloaded))
                    {
                        change.rollback().await;
                        return Err(error);
                    }
                }
                let leases = if notification_only {
                    Ok(())
                } else {
                    self.revoke_ui_leases(plugin_id)
                };
                if let Err(error) = leases.and_then(|()| self.publish_patch(tx)) {
                    change.rollback().await;
                    return Err(error);
                }
                if was_active || !notification_only {
                    self.kernel
                        .permissions()
                        .set_plugin_grants(plugin_id, grants.clone());
                }
                if retry_failed {
                    self.track_dependents(plugin_id, Vec::new());
                }
                self.logs.record(
                    "info",
                    "security",
                    Some(plugin_id),
                    None,
                    format!("Updated capability grants for '{plugin_id}'"),
                    json!({ "grants": grants, "reloaded": reloaded }),
                );
                let result = PluginPermissionsUpdateResult {
                    plugin_id: plugin_id.to_string(),
                    granted_permissions: grants,
                    reloaded,
                };
                Ok::<_, String>((change.commit(), Ok(result)))
            })
            .await?;
        for id in &revoked {
            self.kernel.events().revoke_executions(id);
        }
        if !desktop_revoked.is_empty() {
            self.revoke_desktop_leases_if_applicable(&desktop_revoked)
                .await;
        }
        drop(serial);
        notify.await;
        if notification_only {
            self.kernel.notify_ui_changed().await;
        }
        result
    }
}

pub(super) fn validate_grants(
    manifest: &PluginManifestV2,
    grants: &[String],
) -> Result<(), String> {
    let allowed = &manifest.permissions;
    if grants.iter().any(|grant| {
        grant.is_empty()
            || (grant == PERM_UI_NOTIFY && manifest.ui.notifications.is_none())
            || !allowed
                .required
                .iter()
                .chain(&allowed.optional)
                .any(|declared| agistack_runtime::permission_matches(declared, grant))
    }) {
        return Err("plugin_manager/undeclared_grant".into());
    }
    Ok(())
}
