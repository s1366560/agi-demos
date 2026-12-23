//! Review metadata for signed services skipped after a host contract change.
//! Never insert the old guest into the runtime, UI graph or artifact cache.
use super::*;
use agistack_runtime::{scoped_api::service::service_name, session_module, PluginManifestV2};

impl PluginManager {
    pub(crate) fn skipped_guest(&self, id: &str) -> Option<(PluginManifestV2, String)> {
        if self.external_plugins_disabled()
            || !is_valid_plugin_id(id)
            || self.manifest_for(id).is_some()
            || self.kernel.active_manifest(id).is_some()
        {
            return None;
        }
        let (record, parallel) = {
            let ledger = self.ledger.read().ok()?;
            (
                ledger.packages.get(id)?.clone(),
                ledger.parallel.contains_key(id),
            )
        };
        let dir = if parallel {
            self.artifact_dir(&record.sha256).ok()?
        } else {
            self.installed_dir.join(id)
        };
        let (old, contracts, trust) = self.read_package_metadata_with_contracts(&dir).ok()?;
        if !trust.trusted
            || !trust.portable
            || trust.signer_key_id.is_none()
            || record.package_trust.as_ref() != Some(&trust)
            || record.plugin_id != id
            || old.id != id
            || record.version != old.version
            || old.runtime.parallel != parallel
            || session_module(&old)
            || service_name(&old).ok()?.is_none()
            || self
                .kernel
                .preflight_guest_service_with_contracts(&old, &contracts)
                .is_ok()
        {
            return None;
        }
        verify_package_entries(&dir, &old).ok()?;
        let binding = trust.binding(&dir).ok()?;
        agipkg::unchanged(&dir, &record.sha256).ok()?;
        Some((old, binding))
    }

    pub(crate) fn update_manifest(&self, id: &str) -> Option<PluginManifestV2> {
        self.manifest_for(id)
            .or_else(|| self.skipped_guest(id).map(|(old, _)| old))
    }

    // Only the reviewed successor may replace an unloaded guest. Recheck the
    // original files under the install lock before deriving its former grants.
    pub(super) fn validate_guest_repair(
        &self,
        old: &PluginManifestV2,
        next: &PluginManifestV2,
    ) -> Result<(), String> {
        if !next.runtime.parallel
            || session_module(next)
            || service_name(old).ok() != service_name(next).ok()
            || self.has_instances(&next.id)
        {
            return Err("incompatible service repair".into());
        }
        Ok(())
    }
}
