//! Pair the prospective default with its verified predecessor. No persisted
//! document can name code outside this installation's two signed slots.
use crate::{
    agipkg, fiber_bridge::InstalledPackageState, log_store::InstalledVersionRecord,
    manager::PluginManager,
};
use agistack_runtime::{session_module, PluginManifestV2, SessionModule, ZeroPrivilegePlugin};
use std::sync::Arc;

fn load(pkg: &InstalledPackageState) -> Result<SessionModule, String> {
    let artifact = pkg
        .dir
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("invalid session artifact path")?
        .to_owned();
    if artifact.len() != 64 || !artifact.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("immutable session artifact required".into());
    }
    let bytes = super::disk_rows::guest_bytes(&pkg.dir, &pkg.manifest)?;
    agipkg::unchanged(&pkg.dir, &artifact)?;
    Ok(SessionModule {
        artifact,
        manifest: pkg.manifest.clone(),
        bytes,
    })
}

impl PluginManager {
    /// Compare the signed contracts without executing either artifact. Disabled
    /// upgrades must be usable in both directions when activation resumes.
    pub(super) fn open_session_predecessor(
        &self,
        next: &PluginManifestV2,
        record: &InstalledVersionRecord,
    ) -> Result<InstalledPackageState, String> {
        let prior = self.open_artifact(&next.id, record)?;
        let old = &prior.manifest;
        if !(session_module(old) || self.kernel.retains_policy(old).map_err(|e| e.to_string())?)
            || old.permissions != next.permissions
            || old.events != next.events
            || old.routes != next.routes
            || old.runtime != next.runtime
            || old.dependencies != next.dependencies
            || old.provides != next.provides
            || old.settings != next.settings
            || old.ui != next.ui
            || old.projections != next.projections
        {
            return Err("session releases must share one interface and authority".into());
        }
        Ok(prior)
    }

    pub(super) async fn compile_session_pair(
        &self,
        pkg: &InstalledPackageState,
    ) -> Result<Arc<dyn ZeroPrivilegePlugin>, String> {
        let id = &pkg.manifest.id;
        let selected = load(pkg)?;
        let record = {
            let ledger = self
                .ledger
                .read()
                .map_err(|_| "package ledger unavailable")?;
            ledger.parallel.get(id).and_then(|r| {
                let current = ledger.packages.get(id)?;
                if current.sha256 == selected.artifact {
                    r.previous.clone()
                } else {
                    Some(current.clone())
                }
            })
        };
        let previous = if let Some(old) = record {
            let prior = self.open_session_predecessor(&pkg.manifest, &old)?;
            Some(load(&prior)?)
        } else {
            None
        };
        let ptc = Arc::clone(&self.ptc);
        tokio::task::spawn_blocking(move || ptc.compile_session_module(selected, previous))
            .await
            .map_err(|_| "session compiler unavailable")?
            .map_err(|e| e.to_string())
    }
}
