//! Resolve all row identities, optimistic versions and dependency edges
//! before touching credentials or changing any active instance.
use std::collections::{BTreeMap, BTreeSet};

use agistack_runtime::{is_valid_plugin_id, FiberState, PluginManifestV2};

use super::super::permissions::validate_grants;
use crate::config::commit::CONFLICT;
use crate::config::patch::{PluginPatchOverride, ProfilePatchFile};
use crate::manager::{PluginManager, PluginRowChange, PluginRowOp};
use crate::manifest::CompatibilityState;

const INVALID: &str = "plugin_manager/invalid_batch";
const INSTANCE: &str = "plugin_manager/invalid_instance_row";
const MISSING: &str = "plugin_manager/missing_dependency";

pub(super) struct BatchPlan {
    pub manifests: BTreeMap<String, PluginManifestV2>,
    pub stop: Vec<String>,
    pub start: Vec<String>,
    pub removed: BTreeSet<String>,
    pub inserted: BTreeSet<String>,
}

impl PluginManager {
    pub(super) fn plan_batch(
        &self,
        next: &mut ProfilePatchFile,
        changes: &[PluginRowChange],
    ) -> Result<BatchPlan, String> {
        if changes.is_empty() {
            return Err(INVALID.into());
        }
        let registry = self.runtime().plugin_registry();
        let mut manifests: BTreeMap<_, _> = self
            .all_known_manifests()
            .into_iter()
            .map(|(id, manifest, _)| (id, manifest))
            .collect();
        let mut inserted = BTreeSet::new();
        let mut removed = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut disabling = BTreeSet::new();
        let mut affected = BTreeSet::new();
        let mut starting = BTreeSet::new();

        for change in changes {
            let id = &change.row_id;
            if !seen.insert(id) || (change.config.is_none() && change.expected_revision.is_some()) {
                return Err(INVALID.into());
            }
            let has_edits = change.enabled.is_some()
                || change.config.is_some()
                || change.granted_permissions.is_some();
            match change.op {
                PluginRowOp::Patch => {
                    if !is_valid_plugin_id(id) || change.plugin_id.is_some() || !has_edits {
                        return Err(INVALID.into());
                    }
                }
                PluginRowOp::Insert => {
                    let package = change.plugin_id.as_deref().ok_or(INSTANCE)?;
                    if !is_valid_plugin_id(id) || !is_valid_plugin_id(package) || id == package {
                        return Err(INSTANCE.into());
                    }
                    if next.plugins.contains_key(id)
                        || manifests.contains_key(id)
                        || registry.is_active(id)
                    {
                        return Err("plugin_manager/row_conflict".into());
                    }
                    let mut manifest = self.manifest_for(package).ok_or(INSTANCE)?;
                    manifest.id = id.clone();
                    manifests.insert(id.clone(), manifest);
                    next.plugins.insert(
                        id.clone(),
                        PluginPatchOverride {
                            op: Some("insert".into()),
                            plugin_id: Some(package.into()),
                            source: self.instance_source(package),
                            enabled: Some(false),
                            instance_key: Some(uuid::Uuid::new_v4().to_string()),
                            ..Default::default()
                        },
                    );
                    inserted.insert(id.clone());
                }
                PluginRowOp::Remove => {
                    if change.plugin_id.is_some()
                        || has_edits
                        || self.instance_package(id).is_none()
                    {
                        return Err(INSTANCE.into());
                    }
                    next.plugins.remove(id);
                    removed.insert(id.clone());
                }
            }
            let manifest = manifests.get(id).ok_or(INVALID)?;
            if let Some(enabled) = change.enabled {
                next.set_enabled(id, enabled, self.is_default_enabled(id));
            }
            if let Some(grants) = &change.granted_permissions {
                validate_grants(manifest, grants)?;
                next.set_granted_permissions(id, grants.clone(), &manifest.permissions.required);
            }
            if change.config.is_some() {
                let previous = next.config_revision(id);
                if change.expected_revision.is_some_and(|rev| rev != previous) {
                    return Err(CONFLICT.into());
                }
                next.plugins.entry(id.clone()).or_default().config_revision =
                    Some(previous.checked_add(1).ok_or(CONFLICT)?);
            }
            let active = registry.is_active(id);
            let enabled = !removed.contains(id) && change.enabled.unwrap_or(active);
            if active
                && (!enabled || change.granted_permissions.is_some() || change.config.is_some())
            {
                affected.insert(id.clone());
            }
            if !enabled {
                disabling.insert(id.clone());
            } else if !active {
                starting.insert(id.clone());
            }
        }
        next.validate_supported()?;
        self.validate_instances(next)?;

        // An explicit disable may not cascade implicitly. A reload, however,
        // must preserve active dependants, including capability/event edges.
        let mut stop = Vec::new();
        let mut stopped = BTreeSet::new();
        for id in &affected {
            for dependent in registry.teardown_order(id) {
                if !disabling.contains(&dependent) {
                    if disabling.contains(id) {
                        return Err(MISSING.into());
                    }
                    starting.insert(dependent.clone());
                }
                if stopped.insert(dependent.clone()) {
                    stop.push(dependent);
                }
            }
        }
        let mut available = BTreeSet::new();
        for fiber in registry.list() {
            if fiber.state == FiberState::Active && !stopped.contains(&fiber.id) {
                available.insert(fiber.id);
                available.extend(fiber.provided_capabilities);
            }
        }
        let pending = starting
            .into_iter()
            .map(|id| {
                let manifest = manifests.get(&id).ok_or(INVALID)?;
                if manifest.validate().is_err()
                    || self.evaluate_manifest_compat(manifest).state
                        == CompatibilityState::Incompatible
                {
                    return Err(INVALID);
                }
                Ok(manifest)
            })
            .collect::<Result<_, _>>()?;
        let start = activation_order(pending, available)?;
        Ok(BatchPlan {
            manifests,
            stop,
            start,
            removed,
            inserted,
        })
    }
}
fn activation_order(
    mut pending: Vec<&PluginManifestV2>,
    mut available: BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let mut ordered = Vec::new();
    while !pending.is_empty() {
        let before = pending.len();
        let mut deferred = Vec::new();
        for manifest in pending {
            if !manifest
                .required_dependency_targets()
                .iter()
                .all(|dep| available.contains(dep))
            {
                deferred.push(manifest);
                continue;
            }
            available.insert(manifest.id.clone());
            available.extend(manifest.provides.iter().cloned());
            available.extend(
                manifest
                    .events
                    .handles
                    .iter()
                    .map(|event| format!("event:{}", event.topic)),
            );
            ordered.push(manifest.id.clone());
        }
        if deferred.len() == before {
            return Err(MISSING.into());
        }
        pending = deferred;
    }
    Ok(ordered)
}
