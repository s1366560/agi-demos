use std::collections::BTreeSet;

use agistack_runtime::{FiberState, PluginManifestV2};
use serde_json::json;

use crate::config::patch::ProfilePatchFile;
use crate::fiber_bridge::PluginToggleResult;
use crate::manager::PluginManager;
use crate::manifest::CompatibilityState;

impl PluginManager {
    /// Enable or disable any plugin uniformly with zero-privilege dependency-graph safety.
    pub async fn toggle_plugin(
        &self,
        plugin_id: &str,
        enabled: bool,
        cascade: bool,
    ) -> Result<PluginToggleResult, String> {
        self.toggle_plugin_at_revision(plugin_id, enabled, cascade, None)
            .await
    }

    pub async fn toggle_plugin_at_revision(
        &self,
        plugin_id: &str,
        enabled: bool,
        cascade: bool,
        expected_patch_revision: Option<u64>,
    ) -> Result<PluginToggleResult, String> {
        let serial = self.lock_profile().await?;
        let mut tx = self.begin_patch(expected_patch_revision)?;
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        let was_active = self.runtime().plugin_registry().is_active(plugin_id);
        let candidates = if !cascade {
            Vec::new()
        } else if enabled {
            let tracked = self.tracked_dependents(plugin_id);
            if tracked.is_empty() {
                self.discover_default_enabled_dependents(plugin_id, &manifest, &tx.next)
            } else {
                tracked
            }
        } else {
            self.runtime().plugin_registry().teardown_order(plugin_id)
        };
        let change = self.stage_lifecycle(
            std::iter::once(plugin_id).chain(candidates.iter().map(String::as_str)),
        )?;
        let (notify, result) = change
            .view()
            .run(async {
                let mut activated = Vec::new();
                let affected = if enabled {
                    let compat = self.evaluate_manifest_compat(&manifest);
                    if compat.state == CompatibilityState::Incompatible {
                        return Err(format!(
                            "plugin '{plugin_id}' is incompatible: {}",
                            compat
                                .reason
                                .as_deref()
                                .unwrap_or("engine constraint mismatch")
                        ));
                    }
                    if !was_active {
                        if let Err(error) = self.activate_known_plugin(plugin_id).await {
                            change.rollback().await;
                            return Err(error);
                        }
                        activated.push(plugin_id.to_string());
                    }
                    if cascade {
                        if let Err(error) = self
                            .reactivate_dependents_topologically(&candidates, &mut activated)
                            .await
                        {
                            change.rollback().await;
                            return Err(error);
                        }
                    }
                    let mut affected = activated.clone();
                    if was_active {
                        affected.insert(0, plugin_id.to_string());
                    }
                    affected
                } else if was_active {
                    self.kernel
                        .unload_plugin(plugin_id, cascade)
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    vec![plugin_id.to_string()]
                };

                for id in &affected {
                    tx.next
                        .set_enabled(id, enabled, self.is_default_enabled(id));
                }
                let next_cascade_deps = if cascade && (enabled || was_active) {
                    let deps: Vec<String> = if enabled {
                        Vec::new()
                    } else {
                        affected
                            .iter()
                            .rev()
                            .filter(|id| id.as_str() != plugin_id)
                            .cloned()
                            .collect()
                    };
                    if deps.is_empty() {
                        tx.next.cascade_disabled_dependents.remove(plugin_id);
                    } else {
                        tx.next
                            .cascade_disabled_dependents
                            .insert(plugin_id.to_string(), deps.clone());
                    }
                    Some(deps)
                } else {
                    None
                };
                let mut leases = None;
                let commit = (|| {
                    if !enabled {
                        leases = self.stage_ui_revocation(affected.iter().map(String::as_str))?;
                    }
                    self.publish_patch(tx)
                })();
                if let Err(error) = commit {
                    change.rollback().await;
                    self.restore_ui_revocation(leases, &error)?;
                    return Err(error);
                }
                if let Some(deps) = next_cascade_deps {
                    self.track_dependents(plugin_id, deps);
                }

                let state = self
                    .kernel
                    .context()
                    .fiber_info(plugin_id)
                    .map(|f| f.state)
                    .unwrap_or(if enabled {
                        FiberState::Active
                    } else {
                        FiberState::Disposed
                    });

                self.logs.record(
                    "info",
                    "lifecycle",
                    Some(plugin_id),
                    None,
                    format!(
                        "{} plugin '{plugin_id}' (cascade={cascade})",
                        if enabled { "Enabled" } else { "Disabled" }
                    ),
                    json!({ "enabled": enabled, "affected": affected }),
                );

                Ok::<_, String>((
                    change.commit(),
                    PluginToggleResult {
                        plugin_id: plugin_id.to_string(),
                        enabled,
                        state,
                        needs_restart: false,
                        needs_reload: false,
                        affected_plugins: affected,
                    },
                ))
            })
            .await?;
        if !enabled {
            let mut desktop_revoked = Vec::new();
            for id in &result.affected_plugins {
                self.kernel.events().revoke_executions(id);
                if was_active && self.has_desktop_capabilities(id, &[]) {
                    desktop_revoked.push(id.clone());
                }
            }
            self.revoke_desktop_leases_if_applicable(&desktop_revoked)
                .await;
        }
        drop(serial);
        notify.await;
        Ok(result)
    }

    pub(super) fn tracked_dependents(&self, plugin_id: &str) -> Vec<String> {
        self.cascade_disabled_dependents
            .read()
            .ok()
            .and_then(|map| map.get(plugin_id).cloned())
            .unwrap_or_default()
    }

    pub(super) fn track_dependents(&self, plugin_id: &str, deps: Vec<String>) {
        if let Ok(mut map) = self.cascade_disabled_dependents.write() {
            if deps.is_empty() {
                map.remove(plugin_id);
            } else {
                map.insert(plugin_id.to_string(), deps);
            }
        }
    }

    pub(super) fn is_default_enabled(&self, plugin_id: &str) -> bool {
        let is_disk = self
            .packages
            .read()
            .ok()
            .is_some_and(|g| g.contains_key(plugin_id));
        if is_disk {
            true
        } else {
            self.default_enabled
                .read()
                .ok()
                .is_some_and(|g| g.is_empty() || g.contains(plugin_id))
        }
    }

    fn discover_default_enabled_dependents(
        &self,
        root_id: &str,
        root_manifest: &PluginManifestV2,
        patch: &ProfilePatchFile,
    ) -> Vec<String> {
        let mut root_targets: BTreeSet<String> = BTreeSet::new();
        root_targets.insert(root_id.to_string());
        for p in &root_manifest.provides {
            root_targets.insert(p.clone());
        }
        for h in &root_manifest.events.handles {
            root_targets.insert(format!("event:{}", h.topic));
        }
        // A tracked cascade restores previously active rows. Discovery has no
        // such history, so only restore opted-in instances.
        let mut all = self.all_known_manifests();
        all.retain(|(id, _, _)| match patch.plugins.get(id) {
            Some(row) if row.op.as_deref() == Some("insert") => patch.is_enabled(id, false),
            _ => self.is_default_enabled(id),
        });
        let registry = self.kernel.context().plugin_registry();
        let mut selected = Vec::new();
        let mut selected_set = BTreeSet::new();
        loop {
            let mut added = false;
            for (id, manifest, _) in &all {
                if id == root_id || selected_set.contains(id) || registry.is_active(id) {
                    continue;
                }
                let depends_on_wave = manifest
                    .required_dependency_targets()
                    .iter()
                    .any(|dep| root_targets.contains(dep));
                if depends_on_wave {
                    selected_set.insert(id.clone());
                    selected.push(id.clone());
                    root_targets.insert(id.clone());
                    for p in &manifest.provides {
                        root_targets.insert(p.clone());
                    }
                    for h in &manifest.events.handles {
                        root_targets.insert(format!("event:{}", h.topic));
                    }
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        selected
    }

    pub(super) async fn reactivate_dependents_topologically(
        &self,
        candidates: &[String],
        activated: &mut Vec<String>,
    ) -> Result<(), String> {
        let mut pending: Vec<&String> = candidates
            .iter()
            .filter(|id| !self.runtime().plugin_registry().is_active(id))
            .collect();
        while !pending.is_empty() {
            let before = pending.len();
            let mut deferred = Vec::new();
            for id in pending {
                let manifest = self
                    .manifest_for(id)
                    .ok_or_else(|| format!("plugin '{id}' not found"))?;
                if !manifest
                    .required_dependency_targets()
                    .iter()
                    .all(|target| self.kernel.is_dependency_satisfied(target))
                {
                    deferred.push(id);
                    continue;
                }
                if self.evaluate_manifest_compat(&manifest).state
                    == CompatibilityState::Incompatible
                {
                    return Err(format!("dependent plugin '{id}' is incompatible"));
                }
                self.activate_known_plugin(id).await?;
                activated.push(id.clone());
            }
            if deferred.len() == before {
                return Err(format!("missing dependency for plugin '{}'", deferred[0]));
            }
            pending = deferred;
        }
        Ok(())
    }
}
