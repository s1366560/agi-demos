//! Dual-format Plugin Market Index service combining:
//! - DeepSeek Harness Format 1 `index.json` (`plugin-market-index`) validation
//!   with JSON-path errors and descending SemVer version sorting.
//! - `dsh-plugin-hub` (`api.dsh-plugin.org`) compact short-key catalog normalizer
//!   (`s/o/n/vr/c/t/f/d/r/v/u/a/sg/fk`).
//! - Built-in offline Official Curated Catalog.
//! - 1-hour on-disk index cache with stale fallback + CJK-bigram-aware fuzzy search.
//! - Safe package README/detail reader (1 MiB cap, traversal guard, frontmatter strip).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agistack_net_guard::{
    read_response_json_strict, validate_url_static, NetGuardPolicy, ValidatedHttpClient,
};
use agistack_runtime::PluginRuntimeKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::builtin_catalog::{find_curated_plugin, official_curated_plugins};
use crate::manifest::{sanitize_plugin_id, CompatibilityReport, CompatibilityStore, SemVer};

const CACHE_TTL_SECS: u64 = 3600;
const MARKET_MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketIndexKind {
    Builtin,
    DshV1,
    DshHubApi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketIndexConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: MarketIndexKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: i32,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketVersionEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_key_id: Option<String>,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Normalized market plugin record across built-in, DSH v1, and `dsh-plugin.org` sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketPluginSummary {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locales: BTreeMap<String, Value>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub category: String,
    pub kind: PluginRuntimeKind,
    pub keywords: Vec<String>,
    pub index_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_range: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub stars: u64,
    #[serde(default)]
    pub forks: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub versions: Vec<MarketVersionEntry>,
    pub install_spec: String,
    #[serde(default)]
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<CompatibilityReport>,
}

#[derive(Debug, Clone, Default)]
pub struct MarketSearchQuery {
    pub query: Option<String>,
    pub category: Option<String>,
    pub kind: Option<String>,
    pub index_id: Option<String>,
    pub sort: Option<String>,
    pub installed_only: bool,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketSearchResponse {
    pub items: Vec<MarketPluginSummary>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub categories: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedIndexFile {
    fetched_at_secs: u64,
    items: Vec<MarketPluginSummary>,
}

/// Manages market index configuration, remote/cached index parsing, and CJK-aware search.
pub struct PluginMarketService {
    config_path: PathBuf,
    cache_dir: PathBuf,
    indexes: RwLock<Vec<MarketIndexConfig>>,
}

impl PluginMarketService {
    pub fn open(profile_dir: &Path) -> Self {
        let config_path = profile_dir.join("market-indexes.json");
        let cache_dir = profile_dir.join("market-cache");
        let indexes = load_or_default_indexes(&config_path);
        Self {
            config_path,
            cache_dir,
            indexes: RwLock::new(indexes),
        }
    }

    pub fn list_indexes(&self) -> Vec<MarketIndexConfig> {
        self.indexes.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn replace_indexes(
        &self,
        mut next: Vec<MarketIndexConfig>,
    ) -> Result<Vec<MarketIndexConfig>, String> {
        if !next.iter().any(|i| i.kind == MarketIndexKind::Builtin) {
            next.insert(0, default_builtin_index());
        }
        for idx in &next {
            if idx.id.trim().is_empty() || idx.name.trim().is_empty() {
                return Err("market index id and name must not be empty".into());
            }
            if idx.kind != MarketIndexKind::Builtin {
                validate_index_url(&idx.url)?;
            }
        }
        next.sort_by_key(|i| i.priority);
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
        std::fs::write(&self.config_path, body)
            .map_err(|e| format!("write {}: {e}", self.config_path.display()))?;
        if let Ok(mut guard) = self.indexes.write() {
            *guard = next.clone();
        }
        Ok(next)
    }

    pub async fn search(
        &self,
        query: &MarketSearchQuery,
        installed_versions: &BTreeMap<String, String>,
        compat: &CompatibilityStore,
    ) -> MarketSearchResponse {
        let indexes = self.list_indexes();
        let mut merged: BTreeMap<String, MarketPluginSummary> = BTreeMap::new();
        let mut warnings = Vec::new();

        for idx in indexes {
            if !idx.enabled {
                continue;
            }
            if let Some(filter_idx) = &query.index_id {
                if !filter_idx.is_empty() && filter_idx != &idx.id {
                    continue;
                }
            }
            match self.load_index_items(&idx).await {
                Ok(items) => {
                    for item in items {
                        merged.entry(item.id.clone()).or_insert(item);
                    }
                }
                Err(err) => warnings.push(format!("index '{}' unavailable: {err}", idx.id)),
            }
        }

        let mut categories_set = std::collections::BTreeSet::new();
        let mut scored: Vec<(i64, MarketPluginSummary)> = Vec::new();

        for mut item in merged.into_values() {
            categories_set.insert(item.category.clone());
            if let Some(inst_ver) = installed_versions.get(&item.id) {
                item.installed = true;
                item.installed_version = Some(inst_ver.clone());
                item.update_available =
                    match (SemVer::parse(&item.version), SemVer::parse(inst_ver)) {
                        (Ok(latest), Ok(cur)) => latest > cur,
                        _ => item.version != *inst_ver,
                    };
            }
            item.compatibility = Some(compat.evaluate(
                &item.id,
                &item.version,
                item.engine_range.as_deref(),
                &item.platforms,
            ));

            if query.installed_only && !item.installed {
                continue;
            }
            if let Some(cat) = query
                .category
                .as_deref()
                .filter(|s| !s.trim().is_empty() && *s != "all")
            {
                if !item.category.eq_ignore_ascii_case(cat.trim()) {
                    continue;
                }
            }
            if let Some(kind_filter) = query
                .kind
                .as_deref()
                .filter(|s| !s.trim().is_empty() && *s != "all")
            {
                let kind_str = serde_json::to_value(item.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                if !kind_str.eq_ignore_ascii_case(kind_filter.trim()) {
                    continue;
                }
            }

            let score = match query
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(q) => {
                    let s = score_plugin_match(&item, q);
                    if s <= 0 {
                        continue;
                    }
                    s
                }
                None => 100,
            };
            scored.push((score, item));
        }

        let sort_key = query
            .sort
            .as_deref()
            .unwrap_or("relevance")
            .to_ascii_lowercase();
        scored.sort_by(|(sa, a), (sb, b)| match sort_key.as_str() {
            "stars" => b.stars.cmp(&a.stars).then_with(|| a.name.cmp(&b.name)),
            "forks" => b.forks.cmp(&a.forks).then_with(|| a.name.cmp(&b.name)),
            "updated" => b
                .updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.name.cmp(&b.name)),
            "name" => a.name.cmp(&b.name),
            _ => sb
                .cmp(sa)
                .then_with(|| b.stars.cmp(&a.stars))
                .then_with(|| a.name.cmp(&b.name)),
        });

        let total = scored.len();
        let page = query.page.max(1);
        let page_size = if query.page_size == 0 {
            24
        } else {
            query.page_size.clamp(1, 100)
        };
        let start = (page - 1).saturating_mul(page_size);
        let items = scored
            .into_iter()
            .skip(start)
            .take(page_size)
            .map(|(_, item)| item)
            .collect();

        MarketSearchResponse {
            items,
            total,
            page,
            page_size,
            categories: categories_set.into_iter().collect(),
            warnings,
        }
    }

    pub async fn versions_for(&self, plugin_id: &str) -> Result<Vec<MarketVersionEntry>, String> {
        if let Some(curated) = find_curated_plugin(plugin_id) {
            return Ok(vec![MarketVersionEntry {
                signer_key_id: None,
                version: curated.version,
                engine_range: Some(curated.engine_range),
                published_at: Some(curated.updated_at),
                download_url: None,
                sha256: None,
            }]);
        }
        let resp = self
            .search(
                &MarketSearchQuery {
                    query: Some(plugin_id.to_string()),
                    page: 1,
                    page_size: 50,
                    ..Default::default()
                },
                &BTreeMap::new(),
                &CompatibilityStore::default(),
            )
            .await;
        if let Some(found) = resp
            .items
            .into_iter()
            .find(|p| p.id == plugin_id || p.name == plugin_id)
        {
            if !found.versions.is_empty() {
                return Ok(found.versions);
            }
            return Ok(vec![MarketVersionEntry {
                signer_key_id: None,
                version: found.version,
                engine_range: found.engine_range,
                published_at: found.updated_at,
                download_url: None,
                sha256: None,
            }]);
        }
        Err(format!(
            "plugin '{plugin_id}' not found in enabled market indexes"
        ))
    }

    async fn load_index_items(
        &self,
        idx: &MarketIndexConfig,
    ) -> Result<Vec<MarketPluginSummary>, String> {
        if idx.kind == MarketIndexKind::Builtin {
            return Ok(official_curated_plugins()
                .into_iter()
                .map(|c| MarketPluginSummary {
                    locales: BTreeMap::new(),
                    id: c.id.clone(),
                    name: c.name,
                    version: c.version.clone(),
                    description: c.description,
                    author: c.author,
                    category: c.category,
                    kind: c.kind,
                    keywords: c.keywords,
                    index_id: idx.id.clone(),
                    engine_range: Some(c.engine_range.clone()),
                    platforms: c.platforms,
                    stars: c.stars,
                    forks: c.forks,
                    homepage: Some("https://github.com/s1366560/agi-demos".into()),
                    repository: Some("https://github.com/s1366560/agi-demos".into()),
                    icon_url: None,
                    updated_at: Some(c.updated_at.clone()),
                    versions: vec![MarketVersionEntry {
                        signer_key_id: None,
                        version: c.version,
                        engine_range: Some(c.engine_range),
                        published_at: Some(c.updated_at),
                        download_url: None,
                        sha256: None,
                    }],
                    install_spec: c.id,
                    installed: false,
                    installed_version: None,
                    update_available: false,
                    compatibility: None,
                })
                .collect());
        }

        let cache_file = self
            .cache_dir
            .join(format!("{}.json", sanitize_plugin_id(&idx.id)));
        let now_secs = now_epoch_secs();
        let cached = std::fs::read_to_string(&cache_file)
            .ok()
            .and_then(|raw| serde_json::from_str::<CachedIndexFile>(&raw).ok());
        if let Some(c) = &cached {
            if now_secs.saturating_sub(c.fetched_at_secs) < CACHE_TTL_SECS {
                return Ok(c.items.clone());
            }
        }

        let fetch_res = self.fetch_remote_index(idx).await;
        match fetch_res {
            Ok(items) => {
                let _ = std::fs::create_dir_all(&self.cache_dir);
                let payload = CachedIndexFile {
                    fetched_at_secs: now_secs,
                    items: items.clone(),
                };
                if let Ok(raw) = serde_json::to_string(&payload) {
                    let _ = std::fs::write(&cache_file, raw);
                }
                Ok(items)
            }
            Err(err) => {
                // Stale cache fallback mirrors dsh-plugin-hub's resilient offline behavior.
                if let Some(stale) = cached {
                    Ok(stale.items)
                } else {
                    Err(err)
                }
            }
        }
    }

    async fn fetch_remote_index(
        &self,
        idx: &MarketIndexConfig,
    ) -> Result<Vec<MarketPluginSummary>, String> {
        let policy = market_net_guard_policy();
        let (client, url) = ValidatedHttpClient::new(policy)
            .prepare_url(&idx.url)
            .await
            .map_err(|e| format!("fetch {}: {e}", idx.url))?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("fetch {}: {e}", idx.url))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} from {}", resp.status(), idx.url));
        }
        let payload: Value = read_response_json_strict(resp, MARKET_MAX_INDEX_BYTES)
            .await
            .map_err(|e| format!("decode JSON from {}: {e}", idx.url))?;

        match idx.kind {
            MarketIndexKind::DshV1 => parse_dsh_v1_index(&payload, &idx.id, &idx.url),
            MarketIndexKind::DshHubApi => parse_dsh_hub_catalog(&payload, &idx.id),
            MarketIndexKind::Builtin => Ok(Vec::new()),
        }
    }
}

/// Validate and parse DeepSeek Harness Format 1 `index.json` (`plugin-market-index`)
/// with exact JSON-path error diagnostics and descending SemVer version ordering.
pub use crate::market_parsers::{
    parse_dsh_hub_catalog, parse_dsh_v1_index, read_package_readme, score_plugin_match,
};

fn default_builtin_index() -> MarketIndexConfig {
    MarketIndexConfig {
        id: "agistack-official".into(),
        name: "AGI Stack Official Curated".into(),
        url: "builtin://agistack-official".into(),
        kind: MarketIndexKind::Builtin,
        enabled: true,
        priority: 0,
    }
}

fn load_or_default_indexes(path: &Path) -> Vec<MarketIndexConfig> {
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(mut parsed) = serde_json::from_str::<Vec<MarketIndexConfig>>(&raw) {
            if !parsed.iter().any(|i| i.kind == MarketIndexKind::Builtin) {
                parsed.insert(0, default_builtin_index());
            }
            return parsed;
        }
    }
    vec![default_builtin_index()]
}

fn market_net_guard_policy() -> NetGuardPolicy {
    NetGuardPolicy::strict()
        .with_timeout(Duration::from_secs(10))
        .with_connect_timeout(Duration::from_secs(5))
        .with_max_response_bytes(MARKET_MAX_INDEX_BYTES)
        .with_user_agent(format!("agistack-plugins/{}", env!("CARGO_PKG_VERSION")))
}

fn validate_index_url(url: &str) -> Result<(), String> {
    let policy = market_net_guard_policy();
    validate_url_static(url, &policy)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn market_replace_and_fetch_block_ssrf_targets() {
        let dir =
            std::env::temp_dir().join(format!("agistack-market-ssrf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let market = PluginMarketService::open(&dir);

        for bad in [
            "http://127.0.0.1:8000/index.json",
            "http://localhost./index.json",
            "http://[::1]:8000/index.json",
            "http://[::ffff:127.0.0.1]:8000/index.json",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/index.json",
            "http://100.64.0.1/index.json",
            "http://metadata.google.internal/index.json",
            "file:///etc/passwd",
        ] {
            let idx = MarketIndexConfig {
                id: "evil".into(),
                name: "Evil Index".into(),
                url: bad.into(),
                kind: MarketIndexKind::DshV1,
                enabled: true,
                priority: 10,
            };
            let err = market.replace_indexes(vec![idx.clone()]).unwrap_err();
            assert!(
                err.contains("SSRF_DENIED"),
                "replace_indexes must reject {bad} with SSRF_DENIED, got {err}"
            );
            let fetch_err = market.fetch_remote_index(&idx).await.unwrap_err();
            assert!(
                fetch_err.contains("SSRF_DENIED"),
                "fetch_remote_index must reject {bad} with SSRF_DENIED, got {fetch_err}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
