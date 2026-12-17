//! A host-supplied directory is a separate market view. Only the in-memory
//! snapshot contains paths. The client can select an exact signed release.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Mutex;

use super::{MarketIndexConfig, MarketIndexKind, PluginMarketService};
use crate::market_index::local::{check_root, read_archive, scan, Catalog};

pub const LOCAL_INDEX_ID: &str = "agistack-local";
pub const LOCAL_SPEC_PREFIX: &str = "local-market:";

pub(super) fn config() -> MarketIndexConfig {
    MarketIndexConfig {
        id: LOCAL_INDEX_ID.into(),
        name: "Local development".into(),
        url: "local://agistack-local".into(),
        kind: MarketIndexKind::LocalDir,
        enabled: true,
        priority: 100,
        public_key: None,
    }
}

pub(super) fn reserved(idx: &MarketIndexConfig) -> bool {
    idx.kind == MarketIndexKind::LocalDir
        || idx.id.trim() == LOCAL_INDEX_ID
        || idx.url.trim().starts_with("local://")
}

pub(super) struct LocalSource {
    root: PathBuf,
    snapshot: Mutex<Option<Result<Arc<Catalog>, String>>>,
}

fn parse_spec(spec: &str) -> Result<(&str, &str, &str), String> {
    let invalid = "invalid local market spec";
    let (release, sha256) = spec
        .strip_prefix(LOCAL_SPEC_PREFIX)
        .and_then(|s| s.split_once('#'))
        .ok_or(invalid)?;
    let (id, version) = release.split_once('@').ok_or(invalid)?;
    if !agistack_runtime::is_valid_plugin_id(id)
        || semver::Version::parse(version).is_err()
        || sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(invalid.into());
    }
    Ok((id, version, sha256))
}

impl PluginMarketService {
    pub(crate) fn local_selection<'a>(
        &self,
        spec: &'a str,
        inspection_digest: Option<&str>,
    ) -> Result<(&'a str, &'a str), String> {
        if self.local.get().is_none() {
            return Err("local market is disabled".into());
        }
        if inspection_digest.is_none_or(|digest| digest.trim().is_empty()) {
            return Err("local market installation requires an inspection digest".into());
        }
        let (id, version, _) = parse_spec(spec)?;
        Ok((id, version))
    }

    /// Register the local development market once, during host initialization.
    /// The directory is never configurable via the remote index settings API.
    pub fn enable_local_dir(&self, dir: &Path) -> Result<(), String> {
        // A trailing slash can cause symlink_metadata to follow a final link.
        let dir = dir.components().collect::<PathBuf>();
        if !dir.symlink_metadata().is_ok_and(|stat| stat.is_dir()) {
            return Err("local market requires an existing, non-symlink directory".into());
        }
        let root = dir
            .canonicalize()
            .map_err(|e| format!("local market directory: {e}"))?;
        self.local
            .set(LocalSource {
                root,
                snapshot: Mutex::new(None),
            })
            .map_err(|_| "local market directory already configured".into())
    }

    pub(crate) fn local_dir_ready(&self) -> bool {
        self.local
            .get()
            .is_some_and(|source| check_root(&source.root).is_ok())
    }

    pub(crate) fn is_local_dir(&self, dir: &Path) -> bool {
        self.local.get().is_some_and(|source| {
            dir == source.root || dir.canonicalize().is_ok_and(|path| path == source.root)
        })
    }

    pub(super) async fn local_catalog(&self, refresh: bool) -> Result<Arc<Catalog>, String> {
        let source = self.local.get().ok_or("local market is disabled")?;
        // Serialize scans, including first use. A failed refresh invalidates all
        // old entries until the next refresh, with no stale or network fallback.
        let mut cache = source.snapshot.lock().await;
        if !refresh {
            if let Some(snapshot) = &*cache {
                return snapshot.clone();
            }
        }
        // Cancellation during the scan must invalidate the old snapshot too.
        *cache = None;
        let dir = source.root.clone();
        let result = tokio::task::spawn_blocking(move || scan(&dir))
            .await
            .map_err(|_| "local market scan failed".to_owned())
            .and_then(|r| r)
            .map(Arc::new);
        *cache = Some(result.clone());
        result
    }

    pub(crate) async fn read_local_package(&self, spec: &str) -> Result<Vec<u8>, String> {
        let (_, _, digest) = parse_spec(spec)?;
        let source = self.local.get().ok_or("local market is disabled")?;
        let catalog = self.local_catalog(false).await?;
        let path = catalog
            .paths
            .get(spec)
            .ok_or("local market release is missing or changed; refresh the local index")?
            .clone();
        let root = source.root.clone();
        let expected = digest.to_owned();
        let bytes = tokio::task::spawn_blocking(move || {
            let bytes = read_archive(&root, &path)?;
            if crate::market_download::sha256_hex(&bytes) != expected {
                return Err("local market package changed; refresh the local index".to_owned());
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| "failed to read local market package")??;
        if !self.local_catalog(false).await?.paths.contains_key(spec) {
            return Err("local market release changed during read; refresh the local index".into());
        }
        Ok(bytes)
    }
}
