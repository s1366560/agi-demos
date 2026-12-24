//! Build local market metadata from the same signed releases used for
//! publication. Keep only metadata in memory and no filesystem paths on wire.
use std::collections::{btree_map::Entry, BTreeMap};
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use semver::Version;

use super::{locales, output, sha256_hex, MAX_INDEX};
use crate::agipkg;
use crate::market::{MarketPluginSummary, MarketVersionEntry, LOCAL_INDEX_ID, LOCAL_SPEC_PREFIX};

#[derive(Default)]
pub(crate) struct Catalog {
    pub items: Vec<MarketPluginSummary>,
    pub warnings: Vec<String>,
    pub paths: BTreeMap<String, PathBuf>,
}

pub(crate) fn check_root(root: &Path) -> Result<(), String> {
    if root.symlink_metadata().is_ok_and(|stat| stat.is_dir())
        && root.canonicalize().is_ok_and(|dir| dir == root)
    {
        Ok(())
    } else {
        Err("local market directory is unavailable or changed".into())
    }
}

pub(crate) fn read_archive(root: &Path, path: &Path) -> Result<Vec<u8>, String> {
    check_root(root)?;
    if path.parent() != Some(root) || path.extension().is_none_or(|ext| ext != "agipkg") {
        return Err("invalid local market archive path".into());
    }
    let bytes =
        agipkg::read_archive(path).map_err(|e| format!("local market package unavailable: {e}"))?;
    check_root(root)?;
    Ok(bytes)
}

struct Release {
    path: PathBuf,
    summary: MarketPluginSummary,
    entry: MarketVersionEntry,
}

fn inspect(root: &Path, path: PathBuf) -> Result<(Version, Release), String> {
    let bytes = read_archive(root, &path)?;
    let pkg = agipkg::verify_index_release(&bytes, None)?;
    let manifest = pkg.manifest;
    let version = Version::parse(&manifest.version).map_err(|_| "invalid package version")?;
    let digest = sha256_hex(&bytes);
    let spec = format!("{LOCAL_SPEC_PREFIX}{}@{version}#{digest}", manifest.id);
    let published_at = agipkg::read_signature_timestamp(&pkg.files);
    let icon_url = output::icon(&manifest.id, &pkg.files)?.map(|icon| {
        if icon.bytes.is_empty() {
            icon.url
        } else {
            format!("data:image/svg+xml;base64,{}", STANDARD.encode(icon.bytes))
        }
    });
    let contracts =
        crate::compat_resolver::extract_version_contracts_from_manifest(&manifest, &pkg.contracts);
    let entry = MarketVersionEntry {
        install_spec: Some(spec.clone()),
        signer_key_id: pkg.signer_key_id,
        version: manifest.version.clone(),
        prerelease: !version.pre.is_empty(),
        engine_range: manifest.compatibility.host_api.clone(),
        published_at: published_at.clone(),
        download_url: None,
        sha256: Some(digest),
        contracts: Some(contracts),
        visibility: None,
    };
    let summary = MarketPluginSummary {
        locales: locales(&pkg.files)?,
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        description: manifest.description,
        author: manifest.author.unwrap_or_default(),
        category: manifest.category,
        kind: manifest.runtime.kind,
        keywords: manifest.keywords,
        index_id: LOCAL_INDEX_ID.into(),
        engine_range: manifest.compatibility.host_api,
        platforms: manifest.compatibility.platforms,
        stars: 0,
        forks: 0,
        homepage: manifest.homepage,
        repository: manifest.repository,
        icon_url,
        updated_at: published_at,
        versions: Vec::new(),
        install_spec: spec,
        installed: false,
        installed_version: None,
        update_available: false,
        compatibility: None,
        resolution: None,
    };
    Ok((
        version,
        Release {
            path,
            summary,
            entry,
        },
    ))
}

pub(crate) fn scan(root: &Path) -> Result<Catalog, String> {
    check_root(root)?;
    let mut catalog = Catalog::default();
    // None marks a conflict. A third archive must never revive that version.
    let mut packages: BTreeMap<String, BTreeMap<Version, Option<Release>>> = BTreeMap::new();
    let mut size = 0;
    let directory = std::fs::read_dir(root).map_err(|e| format!("read local market: {e}"))?;
    for entry in directory {
        let file = entry.map_err(|e| format!("read local market entry: {e}"))?;
        let path = file.path();
        if path.extension().is_none_or(|ext| ext != "agipkg") {
            continue;
        }
        match inspect(root, path) {
            Err(error) => {
                let warning = format!("{}: {error}", file.file_name().to_string_lossy());
                size += warning.len();
                catalog.warnings.push(warning);
            }
            Ok((version, release)) => {
                let id = &release.summary.id;
                let versions = packages.entry(id.clone()).or_default();
                match versions.entry(version) {
                    Entry::Vacant(slot) => {
                        size += serde_json::to_vec(&(&release.summary, &release.entry))
                            .map_err(|e| e.to_string())?
                            .len();
                        slot.insert(Some(release));
                    }
                    Entry::Occupied(mut slot) => {
                        if let Some(previous) = slot.get_mut() {
                            if previous.entry.sha256 != release.entry.sha256 {
                                catalog.warnings.push(format!(
                                    "conflicting local releases for {id}@{}",
                                    slot.key()
                                ));
                                slot.insert(None);
                            } else if release.path < previous.path {
                                previous.path = release.path;
                            }
                        }
                    }
                }
            }
        }
        if size > MAX_INDEX {
            return Err("local market metadata exceeds 8 MiB".into());
        }
    }
    check_root(root)?;
    catalog.warnings.sort();
    for versions in packages.into_values() {
        let mut summary = None;
        let mut selected_stable = false;
        let mut entries = Vec::new();
        for release in versions.into_values().rev().flatten() {
            catalog
                .paths
                .insert(release.summary.install_spec.clone(), release.path);
            // Prefer the newest stable release. Also expose prerelease-only projects.
            if summary.is_none() || (!selected_stable && !release.entry.prerelease) {
                selected_stable = !release.entry.prerelease;
                summary = Some(release.summary);
            }
            entries.push(release.entry);
        }
        if let Some(mut summary) = summary {
            summary.versions = entries;
            catalog.items.push(summary);
        }
    }
    Ok(catalog)
}
