//! Explicit, local, install-only bootstrap for profiles without an HTTP API.
use crate::{CompatibilityState, PluginInstallRequest, PluginManager, PluginTaskStatus};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

impl PluginManager {
    pub(crate) fn ensure_provisionable(
        &self,
        id: &str,
        preview: &crate::PluginInspectResult,
    ) -> Result<(), String> {
        if self.external_plugins_disabled() {
            return Err("external plugins disabled".into());
        }
        if id != preview.id {
            return Err(format!("expected {id}, got {}", preview.id));
        }
        Ok(())
    }

    /// Preserve inactive packages and surface a repair action for directories
    /// skipped by the boot scanner. Never replace them in an install-only flow.
    pub(super) fn blocked_install(&self, id: &str) -> Result<Option<String>, String> {
        if !agistack_runtime::is_valid_plugin_id(id) {
            return Err("invalid plugin id".into());
        }
        if self.parallel_entry(id).is_some() && self.manifest_for(id).is_none() {
            return Ok(Some(format!(
                "{id} requires explicit repair: invalid default artifact"
            )));
        }
        let dir = self.installed_dir.join(id);
        if !dir.try_exists().map_err(|e| e.to_string())? || self.manifest_for(id).is_some() {
            return Ok(None);
        }
        let reason = self
            .read_installed(&dir)
            .err()
            .unwrap_or_else(|| "package was not loaded".into());
        Ok(Some(format!("{id} requires explicit repair: {reason}")))
    }

    /// Inspect the complete input before the first FIFO mutation. A present
    /// package, including a disabled or quarantined one, is never overwritten.
    pub async fn provision_missing(self: &Arc<Self>, files: &[PathBuf]) -> Result<(), String> {
        let mut pending = Vec::new();
        let mut seen = BTreeSet::new();
        for file in files {
            if !file.is_file() || file.extension().is_none_or(|s| s != "agipkg") {
                return Err("--plugin-package requires a local .agipkg".into());
            }
            let path = file.canonicalize().map_err(|e| e.to_string())?;
            let spec = path
                .to_str()
                .ok_or("package path must be UTF-8")?
                .to_owned();
            let preview = self.inspect_spec(&spec).await?;
            if !preview.trusted
                || !preview.entries_valid
                || preview.compatibility.state == CompatibilityState::Incompatible
            {
                return Err(preview.entry_error.unwrap_or_else(|| {
                    format!("untrusted or incompatible package: {}", preview.id)
                }));
            }
            if !seen.insert(preview.id.clone()) {
                return Err(format!("duplicate bootstrap package: {}", preview.id));
            }
            if preview.installed {
                continue;
            }
            if let Some(reason) = self.blocked_install(&preview.id)? {
                return Err(reason);
            }
            pending.push((spec, preview));
        }

        let mut ordered = Vec::new();
        let mut provided = BTreeSet::new();
        while !pending.is_empty() {
            let available =
                |dep: &String| provided.contains(dep) || self.kernel.is_dependency_satisfied(dep);
            let Some(index) = pending
                .iter()
                .position(|(_, p)| p.dependencies.iter().all(available))
            else {
                let missing = pending
                    .iter()
                    .flat_map(|(_, p)| &p.dependencies)
                    .filter(|d| !available(d))
                    .collect::<BTreeSet<_>>();
                return Err(format!(
                    "missing, disabled or cyclic plugin dependencies: {missing:?}"
                ));
            };
            let (spec, preview) = pending.remove(index);
            provided.insert(preview.id.clone());
            provided.extend(preview.provides);
            ordered.push((
                spec,
                preview.id,
                preview.package_sha256.ok_or("missing preview digest")?,
            ));
        }
        for (spec, id, digest) in ordered {
            let task = self.enqueue_missing_at_digest(
                PluginInstallRequest {
                    spec,
                    accept_risk: false,
                    allow_incompatible: false,
                    risk_reason: None,
                },
                Some(digest),
            )?;
            let done = self
                .tasks
                .wait_for(&task.id, 120_000)
                .await
                .ok_or("bootstrap task missing")?;
            if done.status != PluginTaskStatus::Done {
                return Err(format!(
                    "bootstrap {id}: {}",
                    done.error.unwrap_or(done.stage)
                ));
            }
        }
        Ok(())
    }
}
