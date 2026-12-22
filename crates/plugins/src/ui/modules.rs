//! Immutable client file index. Hash the public tree once per install/boot,
//! then verify only the requested file against the active package snapshot.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use agistack_runtime::{
    manifest::SHARED_CLIENT_MODULES as SHARED, PluginManifestV2, PluginUiRenderer,
};
use sha2::{Digest, Sha256};

use super::PERM_UI_CLIENT_MODULE;
use crate::fiber_bridge::InstalledPackageState;
use crate::manager::PluginManager;
use crate::manifest::read_package_asset;
use crate::market_download::sha256_hex;

#[derive(Debug)]
pub(crate) struct ClientAssetIndex {
    revision: String,
    digests: BTreeMap<String, [u8; 32]>,
}

#[derive(Debug)]
pub struct ClientModules {
    pub sandbox: bool,
    pub version: String,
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
        for path in &files {
            if manifest.runtime.entry.as_deref() == Some(path)
                && !entries(manifest).any(|entry| entry == path)
            {
                continue;
            }
            let (_, data) = read_package_asset(&root, path)?;
            bytes += data.len();
            if bytes > 64 * 1024 * 1024 {
                return Err("client modules exceed 64 MiB".into());
            }
            if manifest.runtime.parallel && (path.ends_with(".mjs") || path.ends_with(".js")) {
                super::imports::check(path, &data, &files, &manifest.ui.external_imports)?;
            }
            let digest: [u8; 32] = Sha256::digest(&data).into();
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update(digest);
            digests.insert(path.clone(), digest);
        }
        Ok(Some(Arc::new(Self {
            revision: format!("{:x}", hash.finalize()),
            digests,
        })))
    }
}

pub(super) fn dependencies(imports: &[String]) -> impl Iterator<Item = &String> {
    imports
        .iter()
        .filter(|name| !SHARED.contains(&name.as_str()))
}

/// The same closure must produce the same revision in default and leased
/// assemblies. Changing a transitive artifact invalidates every consumer.
pub(super) fn ordered_modules(
    mut remaining: BTreeMap<String, (String, ClientModules)>,
) -> Option<Vec<(String, ClientModules)>> {
    let mut graph = Vec::with_capacity(remaining.len());
    let mut revisions = BTreeMap::new();
    while !remaining.is_empty() {
        let name = remaining
            .iter()
            .find(|(_, (_, row))| {
                dependencies(&row.imports).all(|dep| revisions.contains_key(dep))
            })?
            .0
            .clone();
        let (artifact, mut row) = remaining.remove(&name)?;
        let imports: BTreeSet<_> = dependencies(&row.imports)
            .map(|dep| (dep, &revisions[dep]))
            .collect();
        let encoded = serde_json::to_vec(&(artifact, &row.revision, imports)).ok()?;
        row.revision = sha256_hex(&encoded);
        revisions.insert(name.clone(), row.revision.clone());
        graph.push((name, row));
    }
    Some(graph)
}

impl PluginManager {
    pub fn client_modules(&self, id: &str) -> Option<ClientModules> {
        self.active_module(id).map(|(_, module)| module)
    }

    fn active_module(&self, id: &str) -> Option<(InstalledPackageState, ClientModules)> {
        let mut pending = vec![id.to_owned()];
        let mut remaining = BTreeMap::new();
        let mut root = None;
        while let Some(name) = pending.pop() {
            if remaining.contains_key(&name) {
                continue;
            }
            let manifest = self.kernel.active_manifest(&name)?;
            let pkg = self.disk_package_for(&name)?;
            if manifest.ui != pkg.manifest.ui {
                return None;
            }
            let modules = self.package_modules(&name, &pkg)?;
            let artifact = self
                .ledger
                .read()
                .ok()?
                .packages
                .get(&pkg.manifest.id)
                .map_or_else(|| modules.revision.clone(), |p| p.sha256.clone());
            if pkg.manifest.runtime.parallel && pkg.dir.file_name()?.to_str()? != artifact {
                return None;
            }
            pending.extend(dependencies(&modules.imports).cloned());
            if name == id {
                root = Some(pkg);
            }
            remaining.insert(name, (artifact, modules));
        }
        let (_, module) = ordered_modules(remaining)?.pop()?;
        Some((root?, module))
    }

    pub(super) fn package_modules(
        &self,
        id: &str,
        pkg: &InstalledPackageState,
    ) -> Option<ClientModules> {
        let manifest = &pkg.manifest;
        if !self.has_plugin_grant(id, PERM_UI_CLIENT_MODULE) {
            return None;
        }
        let index = pkg.client_assets.as_ref()?;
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
                        && self.has_slot_grant(id, &s.slot)
                })
        };
        for entry in entries(manifest) {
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
            sandbox: manifest.ui.sandboxed(),
            version: manifest.version.clone(),
            revision: index.revision.clone(),
            entries: names,
            imports: manifest.ui.external_imports.clone(),
        })
    }

    pub(super) fn matches_active_asset(
        &self,
        id: &str,
        rev: &str,
        path: &str,
        bytes: &[u8],
    ) -> bool {
        self.active_module(id)
            .filter(|(_, module)| module.revision == rev)
            .and_then(|(p, _)| p.client_assets)
            .and_then(|index| index.digests.get(path).copied())
            .is_some_and(|digest| digest == <[u8; 32]>::from(Sha256::digest(bytes)))
    }

    /// Module routes never fall back to arbitrary files in the installation tree.
    pub fn client_asset(&self, id: &str, rev: &str, path: &str) -> Option<(String, Vec<u8>)> {
        let (pkg, modules) = self.active_module(id)?;
        if modules.revision != rev {
            return None;
        }
        self.package_client_asset(&pkg, &modules, path)
    }

    pub(super) fn package_client_asset(
        &self,
        pkg: &InstalledPackageState,
        modules: &ClientModules,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let index = pkg.client_assets.as_ref()?;
        if !valid_path(path) {
            return None;
        }
        let digest = index.digests.get(path)?;
        let (mime, data) = read_package_asset(&pkg.dir, path).ok()?;
        let actual: [u8; 32] = Sha256::digest(&data).into();
        if actual != *digest
            || (entries(&pkg.manifest).any(|entry| entry == path)
                && !modules.entries.iter().any(|entry| entry == path))
        {
            return None;
        }
        Some((mime, data))
    }
}
