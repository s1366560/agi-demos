//! Immutable, content-addressed releases. A complete artifact is inert until
//! installed-versions.json and the profile patch are published together.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use super::install::TempDirCleanup;
use crate::agipkg::unchanged;
use crate::diagnostics::copy_dir_safe;
use crate::fiber_bridge::{InstalledPackageState, PluginReleaseView};
use crate::log_store::InstalledVersionRecord;
use crate::manager::PluginManager;
use crate::market::read_package_readme;

impl PluginManager {
    pub fn parallel_entry(&self, id: &str) -> Option<(String, u64)> {
        let ledger = self.ledger.read().ok()?;
        let release = ledger.parallel.get(id)?;
        Some((ledger.packages.get(id)?.sha256.clone(), release.revision))
    }

    pub(crate) fn parallel_installation(&self, id: &str) -> Option<String> {
        Some(
            self.ledger
                .read()
                .ok()?
                .parallel
                .get(id)?
                .installation
                .clone(),
        )
    }

    pub(crate) fn parallel_package(
        &self,
        id: &str,
        artifact: &str,
    ) -> Option<InstalledPackageState> {
        let record = {
            let ledger = self.ledger.read().ok()?;
            let release = ledger.parallel.get(id)?;
            let current = ledger.packages.get(id)?;
            if current.sha256 == artifact {
                current
            } else {
                release.previous.as_ref().filter(|r| r.sha256 == artifact)?
            }
            .clone()
        };
        self.open_artifact(id, &record).ok()
    }

    fn artifact_dir(&self, digest: &str) -> Result<PathBuf, String> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid artifact digest".into());
        }
        let root = self.profile_dir.join("artifacts");
        if root.is_symlink() {
            return Err("invalid artifact root".into());
        }
        Ok(root.join(digest))
    }

    pub(super) fn store_artifact(&self, src: &Path, digest: &str) -> Result<(), String> {
        let target = self.artifact_dir(digest)?;
        if target.try_exists().map_err(|e| e.to_string())? {
            return unchanged(&target, digest);
        }
        let tmp = target.with_file_name(format!(".prepare-{}", uuid::Uuid::new_v4()));
        let _cleanup = TempDirCleanup::new(tmp.clone());
        copy_dir_safe(src, &tmp)?;
        unchanged(&tmp, digest)?;
        fs::rename(&tmp, &target).map_err(|e| format!("prepare artifact: {e}"))
    }

    pub(crate) fn open_artifact(
        &self,
        id: &str,
        record: &InstalledVersionRecord,
    ) -> Result<InstalledPackageState, String> {
        let dir = self.artifact_dir(&record.sha256)?;
        unchanged(&dir, &record.sha256)?;
        let (manifest, trust) = self.read_candidate(&dir)?;
        if !manifest.runtime.parallel
            || manifest.id != id
            || record.plugin_id != id
            || manifest.version != record.version
            || !trust.trusted
            || !trust.portable
            || trust.signer_key_id.is_none()
            || record.package_trust.as_ref() != Some(&trust)
        {
            return Err("parallel package identity or publisher trust changed".into());
        }
        crate::verify_package_entries(&dir, &manifest)?;
        Ok(InstalledPackageState {
            package_binding: Some(trust.binding(&dir)?),
            client_assets: self.parallel_client_index(&dir, &manifest, &record.sha256)?,
            source: record.source.clone(),
            readme: read_package_readme(&dir),
            dir,
            manifest,
        })
    }

    pub(super) fn scan_parallel_packages(&self, reserved: &BTreeSet<String>) -> BTreeSet<String> {
        let Ok(ledger) = self.ledger.read().map(|l| l.clone()) else {
            return BTreeSet::new();
        };
        for id in ledger.parallel.keys() {
            if reserved.contains(id) {
                continue;
            }
            let package = ledger
                .packages
                .get(id)
                .and_then(|r| self.parallel_package(id, &r.sha256));
            if let Some(pkg) = package {
                if let Ok(mut packages) = self.packages.write() {
                    packages.insert(id.clone(), pkg);
                }
            } else {
                self.logs.record(
                    "error",
                    "lifecycle",
                    Some(id),
                    None,
                    "Skipped invalid default artifact",
                    serde_json::json!({}),
                );
            }
        }
        ledger.parallel.into_keys().collect()
    }

    /// The profile lock excludes new UI pins. Retain both elected artifacts
    /// and at most one prepared candidate for this installation. Do not touch
    /// unidentified content, modified files, or other installations.
    pub(super) fn collect_unselected(&self, id: &str, prepared: Option<&str>) {
        let Ok(ledger) = self.ledger.read() else {
            return;
        };
        let kept: BTreeSet<&str> = ledger
            .packages
            .values()
            .chain(ledger.parallel.values().filter_map(|r| r.previous.as_ref()))
            .map(|r| r.sha256.as_str())
            .chain(prepared)
            .collect();
        let root = self.profile_dir.join("artifacts");
        if root.is_symlink() {
            return;
        }
        let Ok(entries) = fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(digest) = entry.file_name().into_string() else {
                continue;
            };
            if kept.contains(digest.as_str()) {
                continue;
            }
            let Ok(path) = self.artifact_dir(&digest) else {
                continue;
            };
            if unchanged(&path, &digest).is_err() || self.has_ui_references(id, &digest) {
                continue;
            }
            let Ok((m, trust)) = self.read_candidate(&path) else {
                continue;
            };
            if m.id == id && m.runtime.parallel && trust.trusted && trust.portable {
                TempDirCleanup::new(path).cleanup_now();
            }
        }
    }

    /// Return a coherent pointer pair without disclosing local paths or signer information.
    pub async fn parallel_release(&self, id: &str) -> Result<PluginReleaseView, String> {
        let _serial = self.lock_release_read().await?;
        self.release_view(id)
            .ok_or_else(|| "no parallel release".into())
    }

    pub(crate) fn release_view(&self, id: &str) -> Option<PluginReleaseView> {
        let ledger = self.ledger.read().ok()?;
        let release = ledger.parallel.get(id)?;
        let mut view = PluginReleaseView {
            revision: release.revision,
            artifact: ledger.packages.get(id)?.sha256.clone(),
            previous_artifact: release.previous.as_ref().map(|p| p.sha256.clone()),
            unavailable_optional: release.unavailable_optional.clone(),
        };
        drop(ledger);
        // An optional provider can be installed or disabled independently.
        // The recorded snapshot is only useful when the package isn't mounted.
        if let Some(active) = self.kernel.active_manifest(id) {
            if let Ok(current) = self.validate_parallel_candidate(&active) {
                view.unavailable_optional = current;
            }
        }
        Some(view)
    }
}
