//! Immutable client file index. Hash the public tree once per install/boot,
//! then verify only the requested file against the active package snapshot.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use agistack_runtime::{PluginManifestV2, PluginUiRenderer};
use sha2::{Digest, Sha256};

use super::PERM_UI_CLIENT_MODULE;
use crate::manager::PluginManager;
use crate::manifest::read_package_asset;

#[derive(Debug)]
pub(crate) struct ClientAssetIndex {
    revision: String,
    digests: BTreeMap<String, [u8; 32]>,
}

#[derive(Debug)]
pub struct ClientModules {
    pub revision: String,
    pub entries: Vec<String>,
    pub imports: Vec<String>,
}

fn entries(manifest: &PluginManifestV2) -> impl Iterator<Item = &str> {
    let ui = &manifest.ui;
    ui.views
        .iter()
        .chain(&ui.settings_view)
        .map(|v| (v.renderer, &v.entry))
        .chain(ui.slots.iter().map(|s| (s.renderer, &s.entry)))
        .filter(|(kind, _)| *kind == PluginUiRenderer::ClientModule)
        .filter_map(|(_, entry)| entry.as_deref())
        .filter(|name| name.ends_with(".mjs") || name.ends_with(".js"))
}

use agistack_runtime::manifest::canonical_ui_path as valid_path;

fn list_public_files(root: &Path, rel: &str, files: &mut BTreeSet<String>) -> Result<(), String> {
    if !valid_path(rel) || rel.matches('/').count() > 24 {
        return Err("invalid client module directory".into());
    }
    let dir = crate::manifest::safe_join(root, rel, "client module directory")?;
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = format!("{rel}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if !valid_path(&path) {
            continue;
        }
        if kind.is_dir() {
            list_public_files(root, &path, files)?;
        } else if kind.is_file()
            && matches!(
                path.rsplit('.').next(),
                Some(
                    "mjs"
                        | "js"
                        | "css"
                        | "png"
                        | "jpg"
                        | "jpeg"
                        | "webp"
                        | "svg"
                        | "woff"
                        | "woff2"
                        | "wasm"
                        | "json"
                        | "map"
                )
            )
        {
            files.insert(path);
            if files.len() > 2048 {
                return Err("too many client module files".into());
            }
        }
    }
    Ok(())
}

impl ClientAssetIndex {
    pub(crate) fn build(
        dir: &Path,
        manifest: &PluginManifestV2,
    ) -> Result<Option<Arc<Self>>, String> {
        let mut files: BTreeSet<_> = entries(manifest).map(str::to_string).collect();
        if files.is_empty() {
            return Ok(None);
        }
        let root = dir.canonicalize().map_err(|e| e.to_string())?;
        let mut roots = BTreeSet::new();
        for name in &files {
            if !valid_path(name) {
                return Err("non-canonical client module entry".into());
            }
            if let Some((parent, _)) = name.rsplit_once('/') {
                let public = manifest
                    .assets
                    .ui_dir
                    .as_deref()
                    .map(|s| s.trim_end_matches('/'))
                    .filter(|base| parent == *base || parent.starts_with(&format!("{base}/")))
                    .unwrap_or(parent);
                roots.insert(public.to_owned());
            }
        }
        for rel in roots {
            list_public_files(&root, &rel, &mut files)?;
        }
        let mut digests = BTreeMap::new();
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&manifest.ui).map_err(|e| e.to_string())?);
        let mut bytes = 0;
        for path in files {
            if manifest.runtime.entry.as_deref() == Some(&path)
                && !entries(manifest).any(|entry| entry == path)
            {
                continue;
            }
            let (_, data) = read_package_asset(&root, &path)?;
            bytes += data.len();
            if bytes > 64 * 1024 * 1024 {
                return Err("client modules exceed 64 MiB".into());
            }
            let digest: [u8; 32] = Sha256::digest(&data).into();
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update(digest);
            digests.insert(path, digest);
        }
        Ok(Some(Arc::new(Self {
            revision: format!("{:x}", hash.finalize()),
            digests,
        })))
    }
}

impl PluginManager {
    pub fn client_modules(&self, id: &str) -> Option<ClientModules> {
        let manifest = self.kernel.active_manifest(id)?;
        if !self.has_plugin_grant(id, PERM_UI_CLIENT_MODULE) {
            return None;
        }
        let pkg = self.disk_package_for(id)?;
        let index = pkg.client_assets?;
        if manifest.ui != pkg.manifest.ui {
            return None;
        }
        let mut names = Vec::new();
        let publicly_bound = |entry: &str| {
            manifest
                .ui
                .views
                .iter()
                .chain(&manifest.ui.settings_view)
                .any(|v| {
                    v.renderer == PluginUiRenderer::ClientModule
                        && v.entry.as_deref() == Some(entry)
                })
                || manifest.ui.slots.iter().any(|s| {
                    s.renderer == PluginUiRenderer::ClientModule
                        && s.entry.as_deref() == Some(entry)
                        && self.has_plugin_grant(id, &format!("ui:slot:{}", s.slot))
                })
        };
        for entry in entries(&manifest) {
            if publicly_bound(entry)
                && !names.iter().any(|x| x == entry)
                && index.digests.contains_key(entry)
            {
                names.push(entry.to_owned());
            }
        }
        if names.is_empty() {
            return None;
        }
        Some(ClientModules {
            revision: index.revision.clone(),
            entries: names,
            imports: manifest.ui.external_imports,
        })
    }

    pub(super) fn matches_active_asset(
        &self,
        id: &str,
        rev: &str,
        path: &str,
        bytes: &[u8],
    ) -> bool {
        self.disk_package_for(id)
            .and_then(|p| p.client_assets)
            .filter(|index| index.revision == rev)
            .and_then(|index| index.digests.get(path).copied())
            .is_some_and(|digest| digest == <[u8; 32]>::from(Sha256::digest(bytes)))
    }

    /// Module routes never fall back to arbitrary files in the installation tree.
    pub fn client_asset(&self, id: &str, rev: &str, path: &str) -> Option<(String, Vec<u8>)> {
        let pkg = self.disk_package_for(id)?;
        let index = pkg.client_assets?;
        if index.revision != rev || !valid_path(path) {
            return None;
        }
        let digest = index.digests.get(path)?;
        let (mime, data) = read_package_asset(&pkg.dir, path).ok()?;
        let actual: [u8; 32] = Sha256::digest(&data).into();
        let modules = self.client_modules(id)?;
        if actual != *digest
            || modules.revision != rev
            || (entries(&pkg.manifest).any(|entry| entry == path)
                && !modules.entries.iter().any(|entry| entry == path))
        {
            return None;
        }
        Some((mime, data))
    }
}
