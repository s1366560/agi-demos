//! Release selection must not implicitly toggle a row or authorize new capabilities.

use std::collections::BTreeSet;

use agistack_runtime::{
    manifest::PERM_UI_NOTIFY, permission_matches, validate_json_schema, PluginManifestV2,
};

use crate::config::patch::ProfilePatchFile;
use crate::manager::PluginManager;

#[cfg(test)]
mod tests;

pub(super) struct InstallIntent {
    pub(super) enabled: bool,
    pub(super) grants: Vec<String>,
}

impl PluginManager {
    /// Called under the profile lock, after downloading and validating the archive.
    /// Resolve from the installed row even for a replacement sent through /install.
    pub(super) async fn install_intent(
        &self,
        manifest: &PluginManifestV2,
        patch: &mut ProfilePatchFile,
        approved: &[&str],
        allow_notifications: Option<bool>,
        reviewed: Option<&PluginManifestV2>,
    ) -> Result<InstallIntent, String> {
        let id = &manifest.id;
        if patch
            .instances()
            .any(|(row, package)| row == id || package == id)
        {
            return Err("plugin_manager/row_conflict".into());
        }

        let enabled = patch.is_enabled(id, true);
        let loaded = self.manifest_for(id);
        let previous = loaded.as_ref().or(reviewed);
        // A damaged install is skipped at bootstrap. Its omitted grant list
        // cannot safely be reconstructed from a different, newly supplied package.
        let repairing = previous.is_none()
            && (self
                .installed_dir
                .join(id)
                .try_exists()
                .map_err(|e| e.to_string())?
                || self
                    .ledger
                    .read()
                    .map_err(|_| "package ledger unavailable")?
                    .packages
                    .contains_key(id));
        if let Some(old) = previous {
            // Finish pending vault recovery using the original field policy.
            // Check the candidate without loading code or invoking live validators.
            self.recover_config(old).await?;
        }
        if previous.is_some() || repairing {
            let settings = self.kernel.effective_settings(manifest);
            if let Some(schema) = settings.schema {
                let mut config = patch.config_for(id, &settings.defaults);
                self.hydrate_config_secrets(id, manifest, &mut config).await;
                validate_json_schema(&schema, &config, "$")
                    .map_err(|_| "saved settings incompatible with replacement package")?;
            }
        }
        if !enabled {
            // Disabled code must not run for validation. Keep allowing an existing
            // dependency to be disabled as part of a cascade.
            let prior = previous
                .map(|m| m.required_dependency_targets())
                .unwrap_or_default();
            for dependency in manifest.required_dependency_targets() {
                if !prior.contains(&dependency) && !self.kernel.is_dependency_satisfied(&dependency)
                {
                    return Err(format!(
                        "plugin '{id}' requires unavailable dependency '{dependency}'"
                    ));
                }
            }
        }

        // The patch omits grants equal to the previous manifest's defaults.
        // Read them before changing the defaults, then persist any difference.
        let defaults: &[String] = match previous {
            Some(old) => &old.permissions.required,
            None if repairing => &[],
            None => &manifest.permissions.required,
        };
        let mut allowed = patch.granted_permissions_for(id, defaults);
        allowed.extend(approved.iter().map(|s| s.to_string()));
        // A broader historical capability never implies consent. Nor can an
        // undeclared exact grant saved by an older host turn into consent.
        let retained = previous.is_some_and(|m| m.ui.notifications.is_some())
            && allowed.iter().any(|p| p == PERM_UI_NOTIFY);
        allowed.retain(|p| p != PERM_UI_NOTIFY);
        if manifest.ui.notifications.is_some() && allow_notifications.unwrap_or(retained) {
            allowed.push(PERM_UI_NOTIFY.into());
        }
        let mut seen = BTreeSet::new();
        let mut grants = Vec::new();
        for declared in manifest
            .permissions
            .required
            .iter()
            .chain(&manifest.permissions.optional)
        {
            for old in &allowed {
                // A trailing wildcard can narrow in either direction. Only the
                // narrower capability belongs to both the old and new scopes.
                if (old == PERM_UI_NOTIFY || declared == PERM_UI_NOTIFY) && old != declared {
                    continue;
                }
                let common = if permission_matches(old, declared) {
                    declared
                } else if permission_matches(declared, old) {
                    old
                } else {
                    continue;
                };
                if seen.insert(common) {
                    grants.push(common.clone());
                }
            }
        }
        patch.set_granted_permissions(id, grants.clone(), &manifest.permissions.required);
        Ok(InstallIntent { enabled, grants })
    }
}
