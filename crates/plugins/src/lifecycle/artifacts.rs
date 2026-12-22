//! Immutable, content-addressed releases. A complete artifact is inert until
//! installed-versions.json and the profile patch are published together.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, RwLock,
    },
};

use agistack_runtime::PluginManifestV2;

use super::install::TempDirCleanup;
use crate::agipkg::{unchanged, PackageTrust};
use crate::diagnostics::copy_dir_safe;
use crate::fiber_bridge::{InstalledPackageState, PluginReleaseView};
use crate::log_store::InstalledVersionRecord;
use crate::manager::PluginManager;
use crate::market::read_package_readme;
use crate::ui::ClientAssetIndex;

const MAX_ARTIFACT_CACHE_ENTRIES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ArtifactCacheKey {
    pub(crate) artifact_dir: PathBuf,
    pub(crate) content_sha256: String,
    pub(crate) trust_store_generation: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct VerifiedArtifactMeta {
    pub(crate) manifest: PluginManifestV2,
    pub(crate) trust: Option<PackageTrust>,
    pub(crate) package_binding: Option<String>,
    pub(crate) client_assets: Option<Arc<ClientAssetIndex>>,
    pub(crate) readme: Option<String>,
}

/// Bounded in-memory cache of signature- and digest-verified artifact metadata.
///
/// Keyed by `(artifact_dir, content_sha256, trust_store_generation)` so any
/// trust-store mutation invalidates all cached entries immediately, and an
/// in-flight verification from an older generation can never poison a newer one.
pub(crate) struct ArtifactCache {
    trust_store_generation: AtomicU64,
    entries: RwLock<BTreeMap<ArtifactCacheKey, VerifiedArtifactMeta>>,
    #[cfg(test)]
    hits: AtomicU64,
    #[cfg(test)]
    misses: AtomicU64,
}

impl ArtifactCache {
    pub(crate) fn new() -> Self {
        Self {
            trust_store_generation: AtomicU64::new(1),
            entries: RwLock::new(BTreeMap::new()),
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.trust_store_generation.load(Ordering::Acquire)
    }

    pub(crate) fn bump_trust_store_generation(&self) -> u64 {
        let next = self.trust_store_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.entries.write() {
            guard.clear();
        }
        next
    }

    pub(crate) fn get(
        &self,
        artifact_dir: &Path,
        content_sha256: &str,
    ) -> Option<VerifiedArtifactMeta> {
        let key = ArtifactCacheKey {
            artifact_dir: artifact_dir.to_path_buf(),
            content_sha256: content_sha256.to_owned(),
            trust_store_generation: self.generation(),
        };
        let found = self
            .entries
            .read()
            .ok()
            .and_then(|guard| guard.get(&key).cloned());
        #[cfg(test)]
        if found.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    pub(crate) fn insert(
        &self,
        artifact_dir: PathBuf,
        content_sha256: String,
        generation: u64,
        meta: VerifiedArtifactMeta,
    ) {
        let Ok(mut guard) = self.entries.write() else {
            return;
        };
        if generation != self.generation() {
            return;
        }
        let key = ArtifactCacheKey {
            artifact_dir,
            content_sha256,
            trust_store_generation: generation,
        };
        if !guard.contains_key(&key) && guard.len() >= MAX_ARTIFACT_CACHE_ENTRIES {
            guard.pop_first();
        }
        guard.insert(key, meta);
    }

    pub(crate) fn invalidate_dir(&self, dir: &Path) {
        if let Ok(mut guard) = self.entries.write() {
            guard.retain(|k, _| k.artifact_dir != dir);
        }
    }

    pub(crate) fn invalidate_plugin(&self, plugin_id: &str) {
        if let Ok(mut guard) = self.entries.write() {
            guard.retain(|_, v| v.manifest.id != plugin_id);
        }
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn contains_plugin(&self, plugin_id: &str) -> bool {
        self.entries
            .read()
            .map(|g| g.values().any(|v| v.manifest.id == plugin_id))
            .unwrap_or(false)
    }
}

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
        self.open_artifact_cached(id, &record).ok()
    }

    pub(super) fn artifact_dir(&self, digest: &str) -> Result<PathBuf, String> {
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
        fs::rename(&tmp, &target).map_err(|e| format!("prepare artifact: {e}"))?;
        self.artifact_cache.invalidate_dir(&target);
        Ok(())
    }

    /// Cold-path full verification against disk digest and publisher trust store.
    pub(crate) fn open_artifact(
        &self,
        id: &str,
        record: &InstalledVersionRecord,
    ) -> Result<InstalledPackageState, String> {
        self.open_artifact_fresh(id, record)
    }

    pub(crate) fn open_artifact_fresh(
        &self,
        id: &str,
        record: &InstalledVersionRecord,
    ) -> Result<InstalledPackageState, String> {
        let generation = self.artifact_cache.generation();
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
        let package_binding = Some(trust.binding(&dir)?);
        let client_assets = self.parallel_client_index(&dir, &manifest, &record.sha256)?;
        let readme = read_package_readme(&dir);
        self.artifact_cache.insert(
            dir.clone(),
            record.sha256.clone(),
            generation,
            VerifiedArtifactMeta {
                manifest: manifest.clone(),
                trust: Some(trust),
                package_binding: package_binding.clone(),
                client_assets: client_assets.clone(),
                readme: readme.clone(),
            },
        );
        Ok(InstalledPackageState {
            package_binding,
            client_assets,
            source: record.source.clone(),
            readme,
            dir,
            manifest,
        })
    }

    /// Hot-path O(1) lookup backed by `ArtifactCache`, falling back to full disk verification on miss.
    pub(crate) fn open_artifact_cached(
        &self,
        id: &str,
        record: &InstalledVersionRecord,
    ) -> Result<InstalledPackageState, String> {
        let dir = self.artifact_dir(&record.sha256)?;
        if let Some(meta) = self.artifact_cache.get(&dir, &record.sha256) {
            let trust_ok = meta.trust.as_ref().is_some_and(|trust| {
                trust.trusted
                    && trust.portable
                    && trust.signer_key_id.is_some()
                    && record.package_trust.as_ref() == Some(trust)
            });
            if !meta.manifest.runtime.parallel
                || meta.manifest.id != id
                || record.plugin_id != id
                || meta.manifest.version != record.version
                || !trust_ok
            {
                return Err("parallel package identity or publisher trust changed".into());
            }
            return Ok(InstalledPackageState {
                package_binding: meta.package_binding,
                client_assets: meta.client_assets,
                source: record.source.clone(),
                readme: meta.readme,
                dir,
                manifest: meta.manifest,
            });
        }
        self.open_artifact_fresh(id, record)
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
                .and_then(|r| self.open_artifact_fresh(id, r).ok());
            if let Some(pkg) = package {
                if let Ok(mut packages) = self.packages.write() {
                    packages.insert(id.clone(), pkg);
                }
            } else {
                if let Ok(mut packages) = self.packages.write() {
                    packages.remove(id);
                }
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
                self.artifact_cache.invalidate_dir(&path);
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
