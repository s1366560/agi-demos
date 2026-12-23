//! Resolve bytes through the same signature, service, entry and compatibility
//! checks used by single-package inspection. No DSL aliases, paths or URLs from clients.
use std::path::PathBuf;

use agistack_runtime::PluginManifestV2;

use super::{official_key_id, official_remote, BTreeMap, MarketPluginSummary, PluginManager};
use crate::lifecycle::first_boot::find_seed_archive;
use crate::lifecycle::install::{read_local_archive_bounded, TempDirCleanup};
use crate::{agipkg, CompatibilityState, ResolvedRemotePackage};

pub(super) struct Candidate {
    pub manifest: PluginManifestV2,
    pub source: Option<Source>,
    pub official: bool,
}

pub(super) struct Source {
    pub spec: String,
    pub remote: Option<ResolvedRemotePackage>,
    pub binding: String,
}

pub(super) struct Sources<'a> {
    manager: &'a PluginManager,
    seed: Option<PathBuf>,
    catalog: Option<Result<Vec<MarketPluginSummary>, String>>,
    seed_manifests: Option<Vec<PluginManifestV2>>,
}

impl<'a> Sources<'a> {
    pub fn new(manager: &'a PluginManager) -> Self {
        Self {
            manager,
            seed: manager
                .seed_plugins_dir
                .read()
                .ok()
                .and_then(|dir| dir.clone())
                // The development launcher can seed first boot from the local
                // market. Online pack plans must not select those builds by ID.
                .filter(|dir| !manager.market().is_local_dir(dir)),
            catalog: None,
            seed_manifests: None,
        }
    }

    /// Capability discovery reads signed declarations, never executing unselected guests.
    pub async fn seed_contracts(&mut self) -> &[PluginManifestV2] {
        if self.seed_manifests.is_none() {
            let dir = self.seed.clone();
            let trust = self
                .manager
                .profile_dir
                .join(agipkg::publishers::TRUSTED_PUBLISHERS_FILE);
            let manifests = tokio::task::spawn_blocking(move || {
                let Some(dir) = dir else {
                    return Vec::new();
                };
                let trusted_keys = trust.exists().then_some(trust.as_path());
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    return Vec::new();
                };
                let mut manifests = BTreeMap::new();
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_none_or(|ext| ext != "agipkg") {
                        continue;
                    }
                    let Ok(bytes) = read_local_archive_bounded(&path) else {
                        continue;
                    };
                    let Ok(pkg) = agipkg::verify(&bytes, trusted_keys) else {
                        continue;
                    };
                    if pkg.trusted
                        && find_seed_archive(&dir, &pkg.manifest.id).as_ref() == Some(&path)
                    {
                        manifests.insert(pkg.manifest.id.clone(), pkg.manifest);
                    }
                }
                manifests.into_values().collect()
            })
            .await
            .unwrap_or_default();
            self.seed_manifests = Some(manifests);
        }
        self.seed_manifests.as_deref().unwrap_or_default()
    }

    async fn remote(&mut self, id: &str) -> Result<ResolvedRemotePackage, String> {
        // Cache failures as well: one unreachable index must cost one request per plan.
        if self.catalog.is_none() {
            self.catalog = Some(self.manager.market.default_catalog().await);
        }
        let items = self
            .catalog
            .as_ref()
            .expect("catalog loaded")
            .as_ref()
            .map_err(Clone::clone)?;
        let mut entries = items.iter().filter(|item| item.id == id);
        let item = entries.next().ok_or("unknown package")?;
        if entries.next().is_some() {
            return Err("ambiguous official package".into());
        }
        official_remote(item)
    }

    pub async fn inspect(&mut self, id: &str) -> Result<Candidate, String> {
        let manager = self.manager;
        if manager.external_plugins_disabled()
            || !agistack_runtime::is_valid_plugin_id(id)
            || manager.parallel_entry(id).is_some()
            || manager
                .installed_dir
                .join(id)
                .try_exists()
                .map_err(|e| e.to_string())?
            || !manager
                .patch
                .read()
                .map_err(|_| "profile unavailable")?
                .is_enabled(id, true)
        {
            return Err("unavailable or disabled plugin".into());
        }
        let path = self
            .seed
            .as_deref()
            .and_then(|dir| find_seed_archive(dir, id));
        let (spec, remote, bytes) = if let Some(path) = path {
            let spec = path.to_str().ok_or("invalid seed path")?.to_owned();
            let bytes = tokio::task::spawn_blocking(move || read_local_archive_bounded(&path))
                .await
                .map_err(|_| "failed to read seed package")??;
            (spec, None, bytes)
        } else {
            let remote = self.remote(id).await?;
            let bytes =
                crate::download_remote_archive(&remote.url, remote.expected_sha256.as_deref())
                    .await?;
            (id.to_owned(), Some(remote), bytes)
        };
        let dir = manager
            .profile_dir
            .join("staging")
            .join(format!("plan-{}", uuid::Uuid::new_v4()));
        let _cleanup = TempDirCleanup::new(dir.clone());
        let dest = dir.clone();
        let manifest = tokio::task::spawn_blocking(move || {
            agipkg::extract(&bytes, &dest, true)?;
            crate::load_package_manifest(&dest)
        })
        .await
        .map_err(|_| "failed to inspect package")??;
        let preview = manager
            .inspect_directory(&dir, None, remote.as_ref())
            .await?;
        manager.ensure_provisionable(id, &preview)?;
        if preview.installed
            || !preview.entries_valid
            || !preview.trusted
            || preview.compatibility.state == CompatibilityState::Incompatible
        {
            return Err("unavailable package".into());
        }
        Ok(Candidate {
            manifest,
            official: preview
                .signer_key_id
                .is_some_and(|key| official_key_id().as_ref() == Ok(&key)),
            source: Some(Source {
                spec,
                remote,
                binding: preview.package_sha256.ok_or("missing inspection digest")?,
            }),
        })
    }
}
