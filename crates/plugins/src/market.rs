//! Dual-format Plugin Market Index service combining:
//! - DeepSeek Harness Format 1 `index.json` (`plugin-market-index`) validation
//!   with JSON-path errors and descending SemVer version sorting.
//! - `dsh-plugin-hub` (`api.dsh-plugin.org`) compact short-key catalog normalizer
//!   (`s/o/n/vr/c/t/f/d/r/v/u/a/sg/fk`).
//! - Built-in offline Official Curated Catalog.
//! - Explicit local development index of verified plugin packages.
//! - 1-hour on-disk index cache with stale fallback + CJK-bigram-aware fuzzy search.
//! - Safe package README/detail reader (1 MiB cap, traversal guard, frontmatter strip).

mod cache;
pub(crate) mod errors;
mod local;
mod types;
pub use local::{LOCAL_INDEX_ID, LOCAL_SPEC_PREFIX};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
pub use types::{
    MarketIndexConfig, MarketIndexKind, MarketIndexRefreshResult, MarketPluginSummary,
    MarketSearchQuery, MarketSearchResponse, MarketVersionEntry,
};

use agistack_net_guard::{
    read_response_bytes_strict, validate_url_static, NetGuardPolicy, ValidatedHttpClient,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::builtin_catalog::{find_curated_plugin, official_curated_plugins};
use crate::manifest::{CompatibilityStore, SemVer};

const CACHE_TTL_SECS: u64 = 3600;
const MARKET_MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedIndexFile {
    fetched_at_secs: u64,
    items: Vec<MarketPluginSummary>,
    #[serde(default)]
    host_releases: Vec<crate::compat_resolver::HostReleaseBaseline>,
}

/// Manages market index configuration, remote/cached index parsing, and CJK-aware search.
pub struct PluginMarketService {
    config_path: PathBuf,
    cache_dir: PathBuf,
    indexes: RwLock<Vec<MarketIndexConfig>>,
    requests: cache::Requests,
    local: OnceLock<local::LocalSource>,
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
            requests: Default::default(),
            local: OnceLock::new(),
        }
    }

    pub fn list_indexes(&self) -> Vec<MarketIndexConfig> {
        let mut list = self.indexes.read().map(|g| g.clone()).unwrap_or_default();
        if self.local.get().is_some() {
            list.push(local::config());
        }
        list
    }

    pub fn replace_indexes(
        &self,
        mut next: Vec<MarketIndexConfig>,
    ) -> Result<Vec<MarketIndexConfig>, String> {
        if let Some(pos) = next.iter().position(local::reserved) {
            if self.local.get().is_none() || next[pos] != local::config() {
                return Err("local market configuration is host-managed".into());
            }
            next.remove(pos);
        }
        if !next.iter().any(|i| i.kind == MarketIndexKind::Builtin) {
            next.insert(0, default_builtin_index());
        }
        let mut ids = std::collections::BTreeSet::new();
        for idx in &mut next {
            if local::reserved(idx) {
                return Err("duplicate local market index".into());
            }
            if !ids.insert(idx.id.trim().to_string()) {
                return Err("duplicate market index id".into());
            }
            if idx.id.trim().is_empty() || idx.name.trim().is_empty() {
                return Err("market index id and name must not be empty".into());
            }
            if idx.kind != MarketIndexKind::Builtin {
                validate_index_url(&idx.url)?;
            }
            if let Some(pk) = idx
                .public_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                crate::agipkg::parse_public_key_b64(pk)?;
                idx.public_key = Some(pk.to_owned());
            } else {
                idx.public_key = None;
            }
        }
        next.sort_by_key(|i| i.priority);
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
        let mut guard = self
            .indexes
            .write()
            .map_err(|_| "market settings unavailable")?;
        crate::agipkg::write_atomic(&self.config_path, body.as_bytes())?;
        self.requests.invalidate();
        *guard = next.clone();
        if self.local.get().is_some() {
            next.push(local::config());
        }
        Ok(next)
    }

    /// Force-refresh all enabled online indexes (or one specific index by ID),
    /// bypassing the 1-hour on-disk cache TTL.
    pub async fn refresh_indexes(&self, index_id: Option<&str>) -> Vec<MarketIndexRefreshResult> {
        let indexes = self.list_indexes();
        let mut results = Vec::new();
        for idx in indexes {
            if !idx.selected(index_id) {
                continue;
            }
            let now_ms = chrono::Utc::now().timestamp_millis();
            let sig_required = idx.public_key.is_some();
            match self.load_index_items_with_refresh(&idx, true).await {
                Ok((items, _, _)) => results.push(MarketIndexRefreshResult {
                    id: idx.id,
                    name: idx.name,
                    ok: true,
                    item_count: items.len(),
                    signature_verified: sig_required,
                    fetched_at_ms: now_ms,
                    error: None,
                }),
                Err(err) => results.push(MarketIndexRefreshResult {
                    id: idx.id,
                    name: idx.name,
                    ok: false,
                    item_count: 0,
                    signature_verified: false,
                    fetched_at_ms: now_ms,
                    error: Some(err),
                }),
            }
        }
        results
    }

    pub async fn search(
        &self,
        query: &MarketSearchQuery,
        installed_versions: &BTreeMap<String, String>,
        compat: &CompatibilityStore,
    ) -> MarketSearchResponse {
        self.search_with_host(query, installed_versions, compat, None, "stable")
            .await
    }

    pub async fn search_with_host(
        &self,
        query: &MarketSearchQuery,
        installed_versions: &BTreeMap<String, String>,
        compat: &CompatibilityStore,
        host: Option<&agistack_runtime::HostCapabilitiesSnapshot>,
        channel: &str,
    ) -> MarketSearchResponse {
        let indexes = self.list_indexes();
        let initial = indexes.clone();
        let mut merged: BTreeMap<String, MarketPluginSummary> = BTreeMap::new();
        let mut host_releases: Vec<crate::compat_resolver::HostReleaseBaseline> = Vec::new();
        let mut warnings = Vec::new();

        for idx in indexes {
            if !idx.selected(query.index_id.as_deref()) {
                continue;
            }
            match self
                .load_index_items_with_refresh(&idx, query.force_refresh)
                .await
            {
                Ok((items, releases, notices)) => {
                    warnings.extend(notices);
                    for rel in releases {
                        if !host_releases.iter().any(|existing| existing.id == rel.id) {
                            host_releases.push(rel);
                        }
                    }
                    for item in items {
                        merge_market_summary(&mut merged, item);
                    }
                }
                Err(err) => warnings.push(format!("index '{}' unavailable: {err}", idx.id)),
            }
        }

        if self.list_indexes() != initial {
            merged.clear();
            warnings.push("market sources changed during search; retry".into());
        }
        let mut categories_set = std::collections::BTreeSet::new();
        let mut scored: Vec<(i64, MarketPluginSummary)> = Vec::new();

        for mut item in merged.into_values() {
            categories_set.insert(item.category.clone());
            if let Some(inst_ver) = installed_versions
                .get(&item.id)
                .filter(|_| !item.install_spec.is_empty())
            {
                item.installed = true;
                item.installed_version = Some(inst_ver.clone());
                item.update_available =
                    match (SemVer::parse(&item.version), SemVer::parse(inst_ver)) {
                        (Ok(latest), Ok(cur)) => {
                            if item.index_id == LOCAL_INDEX_ID {
                                for entry in &mut item.versions {
                                    if SemVer::parse(&entry.version).is_ok_and(|v| v < cur) {
                                        entry.install_spec = None;
                                    }
                                }
                            }
                            latest > cur
                        }
                        _ => item.version != *inst_ver,
                    };
            }
            if let Some(host_snap) = host.filter(|_| !item.install_spec.is_empty()) {
                let (resolution, per_version) = crate::compat_resolver::resolve_market_item(
                    &item,
                    host_snap,
                    &host_releases,
                    channel,
                );
                for (entry, vis) in item.versions.iter_mut().zip(per_version) {
                    entry.visibility = Some(vis);
                }
                if let Some(installable) = resolution.latest_installable_version.as_deref() {
                    item.version = installable.to_owned();
                    if let Some(inst_ver) = item.installed_version.as_deref() {
                        item.update_available =
                            match (SemVer::parse(installable), SemVer::parse(inst_ver)) {
                                (Ok(latest), Ok(cur)) => latest > cur,
                                _ => installable != inst_ver,
                            };
                    }
                } else if item.installed {
                    item.update_available = false;
                }
                item.compatibility = Some(compat_report_from_resolution(
                    &item,
                    &resolution,
                    compat,
                    host_snap,
                ));
                item.resolution = Some(resolution);
            } else {
                item.compatibility = (!item.install_spec.is_empty()).then(|| {
                    compat.evaluate(
                        &item.id,
                        &item.version,
                        item.engine_range.as_deref(),
                        &item.platforms,
                    )
                });
            }

            if query.installed_only && !item.installed {
                continue;
            }
            if query.updates_only {
                let upgrade_blocked = item.resolution.as_ref().is_some_and(|r| {
                    r.status
                        == crate::compat_resolver::MarketResolutionStatus::UpdateRequiresUpgrade
                });
                if !item.update_available && !upgrade_blocked {
                    continue;
                }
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
                install_spec: None,
                signer_key_id: None,
                prerelease: found.version.contains('-'),
                version: found.version,
                engine_range: found.engine_range,
                published_at: found.updated_at,
                download_url: None,
                sha256: None,
                contracts: None,
                visibility: None,
            }]);
        }
        if let Some(curated) = find_curated_plugin(plugin_id) {
            return Ok(vec![MarketVersionEntry {
                install_spec: None,
                signer_key_id: None,
                prerelease: curated.version.contains('-'),
                version: curated.version,
                engine_range: Some(curated.engine_range),
                published_at: Some(curated.updated_at),
                download_url: None,
                sha256: None,
                contracts: None,
                visibility: None,
            }]);
        }
        if let Some(warning) = resp.warnings.into_iter().next() {
            return Err(warning);
        }
        Err(format!(
            "plugin '{plugin_id}' not found in enabled market indexes"
        ))
    }

    pub(crate) async fn default_catalog(&self) -> Result<Vec<MarketPluginSummary>, String> {
        let expected = default_github_index();
        let idx = self
            .list_indexes()
            .into_iter()
            .find(|i| {
                i.enabled
                    && i.id == expected.id
                    && i.kind == expected.kind
                    && i.url == expected.url
                    && i.public_key.is_some()
                    && i.public_key == expected.public_key
            })
            .ok_or("official signed index disabled or changed")?;
        self.cached_index(&idx, true)
            .await
            .map(|(items, _, _)| items)
    }

    async fn load_index_items_with_refresh(
        &self,
        idx: &MarketIndexConfig,
        force_refresh: bool,
    ) -> Result<
        (
            Vec<MarketPluginSummary>,
            Vec<crate::compat_resolver::HostReleaseBaseline>,
            Vec<String>,
        ),
        String,
    > {
        if idx.kind == MarketIndexKind::LocalDir {
            let catalog = self.local_catalog(force_refresh).await?;
            return Ok((catalog.items.clone(), Vec::new(), catalog.warnings.clone()));
        }
        if idx.kind == MarketIndexKind::Builtin {
            let items = official_curated_plugins()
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
                    homepage: Some("https://github.com/s1366560/agi-stack".into()),
                    repository: Some("https://github.com/s1366560/agi-stack".into()),
                    icon_url: None,
                    updated_at: Some(c.updated_at.clone()),
                    versions: vec![MarketVersionEntry {
                        install_spec: None,
                        signer_key_id: None,
                        prerelease: c.version.contains('-'),
                        version: c.version,
                        engine_range: Some(c.engine_range),
                        published_at: Some(c.updated_at),
                        download_url: None,
                        sha256: None,
                        contracts: None,
                        visibility: None,
                    }],
                    install_spec: c.id,
                    installed: false,
                    installed_version: None,
                    update_available: false,
                    compatibility: None,
                    resolution: None,
                })
                .collect();
            return Ok((items, Vec::new(), Vec::new()));
        }

        self.cached_index(idx, force_refresh).await
    }

    async fn fetch_remote_index(
        &self,
        idx: &MarketIndexConfig,
    ) -> Result<
        (
            Vec<MarketPluginSummary>,
            Vec<crate::compat_resolver::HostReleaseBaseline>,
        ),
        String,
    > {
        self.fetch_remote_index_with_baselines(idx, market_net_guard_policy())
            .await
    }

    async fn fetch_remote_index_with_baselines(
        &self,
        idx: &MarketIndexConfig,
        policy: NetGuardPolicy,
    ) -> Result<
        (
            Vec<MarketPluginSummary>,
            Vec<crate::compat_resolver::HostReleaseBaseline>,
        ),
        String,
    > {
        let guard = ValidatedHttpClient::new(policy);
        let raw_bytes = fetch_index_bytes(&guard, &idx.url, MARKET_MAX_INDEX_BYTES).await?;

        if let Some(expected_pk) = idx.public_key.as_deref() {
            let sig_url = format!("{}.sig", idx.url);
            let sig_bytes = fetch_index_bytes(&guard, &sig_url, 4096)
                .await
                .map_err(|e| format!("index signature unavailable: {e}"))?;
            let (_, trusted) = crate::market_index::output::verify_index_bytes(
                &raw_bytes,
                &sig_bytes,
                None,
                Some(expected_pk),
            )
            .map_err(|e| format!("index signature verification failed: {e}"))?;
            if !trusted {
                return Err("index signature key does not match configured public_key".into());
            }
        }

        let payload: Value = serde_json::from_slice(&raw_bytes)
            .map_err(|e| format!("decode JSON from {}: {e}", errors::host(&idx.url)))?;

        match idx.kind {
            MarketIndexKind::DshV1 => {
                crate::market_index::v2::parse_market_index_any(&payload, &idx.id, &idx.url)
            }
            MarketIndexKind::DshHubApi => {
                Ok((parse_dsh_hub_catalog(&payload, &idx.id)?, Vec::new()))
            }
            MarketIndexKind::Builtin | MarketIndexKind::LocalDir => Ok((Vec::new(), Vec::new())),
        }
    }
}

fn compat_report_from_resolution(
    item: &MarketPluginSummary,
    resolution: &crate::compat_resolver::MarketPluginResolution,
    compat: &CompatibilityStore,
    host: &agistack_runtime::HostCapabilitiesSnapshot,
) -> crate::manifest::CompatibilityReport {
    use crate::compat_resolver::MarketResolutionStatus;
    match resolution.status {
        MarketResolutionStatus::Installable | MarketResolutionStatus::UpdateRequiresUpgrade => {
            compat.evaluate_for_profile(
                &item.id,
                &item.version,
                item.engine_range.as_deref(),
                &item.platforms,
                Some(&host.profile),
            )
        }
        MarketResolutionStatus::UpgradeRequired | MarketResolutionStatus::UnsupportedOrUnknown => {
            crate::manifest::CompatibilityReport {
                state: crate::manifest::CompatibilityState::Incompatible,
                host_api_version: host.host_api.clone(),
                required_engine: item.engine_range.clone(),
                current_platform: format!("{}/{}", host.os_arch, host.profile),
                reason: resolution.reason.clone(),
            }
        }
    }
}

async fn fetch_index_bytes(
    guard: &ValidatedHttpClient,
    raw: &str,
    budget: usize,
) -> Result<Vec<u8>, String> {
    let (client, url) = guard
        .prepare_url(raw)
        .await
        .map_err(|e| errors::guard(raw, e))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|_| errors::unavailable(raw))?;
    if !resp.status().is_success() {
        return Err(format!(
            "{} HTTP {}",
            errors::unavailable(raw),
            resp.status().as_u16()
        ));
    }
    read_response_bytes_strict(resp, budget)
        .await
        .map_err(|e| errors::guard(raw, e))
}

/// Merge a plugin summary from a lower-priority index into the accumulated map:
/// preserves all unique versions across indexes and promotes strictly newer
/// SemVer releases while keeping higher-priority entries on version ties.
fn merge_market_summary(
    merged: &mut BTreeMap<String, MarketPluginSummary>,
    incoming: MarketPluginSummary,
) {
    let Some(existing) = merged.get_mut(&incoming.id) else {
        merged.insert(incoming.id.clone(), incoming);
        return;
    };

    if incoming.install_spec.is_empty() {
        return;
    }
    if existing.install_spec.is_empty() {
        *existing = incoming;
        return;
    }
    for ver in incoming.versions {
        if !existing.versions.iter().any(|v| v.version == ver.version) {
            existing.versions.push(ver);
        }
    }
    existing.versions.sort_by(|a, b| {
        match (SemVer::parse(&a.version), SemVer::parse(&b.version)) {
            (Ok(sa), Ok(sb)) => sb.cmp(&sa),
            _ => b.version.cmp(&a.version),
        }
    });
    existing.stars = existing.stars.max(incoming.stars);
    existing.forks = existing.forks.max(incoming.forks);

    let incoming_newer = match (
        SemVer::parse(&incoming.version),
        SemVer::parse(&existing.version),
    ) {
        (Ok(inc), Ok(cur)) => inc > cur,
        _ => false,
    };
    if incoming_newer {
        existing.version = incoming.version;
        existing.index_id = incoming.index_id;
        existing.engine_range = incoming.engine_range.or(existing.engine_range.take());
        existing.updated_at = incoming.updated_at.or(existing.updated_at.take());
        if !incoming.description.is_empty() {
            existing.description = incoming.description;
        }
        if incoming.icon_url.is_some() {
            existing.icon_url = incoming.icon_url;
        }
        if !incoming.install_spec.is_empty() {
            existing.install_spec = incoming.install_spec;
        }
    }
}

/// Validate and parse DeepSeek Harness Format 1 `index.json` (`plugin-market-index`)
/// with exact JSON-path error diagnostics and descending SemVer version ordering.
pub use crate::market_parsers::{
    parse_dsh_hub_catalog, parse_dsh_v1_index, read_package_readme, score_plugin_match,
};

pub const DEFAULT_GITHUB_MARKET_INDEX_URL: &str = "https://s1366560.github.io/agi-stack/index.json";

fn default_github_index() -> MarketIndexConfig {
    let pubkey = option_env!("AGISTACK_OFFICIAL_PUBLISHER_KEY")
        .unwrap_or(crate::agipkg::DEFAULT_OFFICIAL_PUBLISHER_KEY);
    MarketIndexConfig {
        id: "agistack-github".into(),
        name: "AGI Stack GitHub Market".into(),
        url: DEFAULT_GITHUB_MARKET_INDEX_URL.into(),
        kind: MarketIndexKind::DshV1,
        enabled: true,
        priority: 0,
        public_key: (!pubkey.trim().is_empty()).then(|| pubkey.to_owned()),
    }
}

fn default_builtin_index() -> MarketIndexConfig {
    MarketIndexConfig {
        id: "agistack-official".into(),
        name: "AGI Stack Official Curated".into(),
        url: "builtin://agistack-official".into(),
        kind: MarketIndexKind::Builtin,
        enabled: true,
        priority: 10,
        public_key: None,
    }
}

fn load_or_default_indexes(path: &Path) -> Vec<MarketIndexConfig> {
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(mut parsed) = serde_json::from_str::<Vec<MarketIndexConfig>>(&raw) {
            parsed.retain(|idx| !local::reserved(idx));
            // GitHub Pages does not redirect the old repository path. Only move
            // the signed default, keeping the user's label, priority and opt-out.
            let official = default_github_index();
            for idx in &mut parsed {
                if idx.id == official.id
                    && idx.kind == official.kind
                    && idx.url == "https://s1366560.github.io/agi-demos/index.json"
                    && idx.public_key.is_some()
                    && idx.public_key == official.public_key
                {
                    idx.url.clone_from(&official.url);
                }
            }
            if !parsed.iter().any(|i| i.kind == MarketIndexKind::Builtin) {
                parsed.push(default_builtin_index());
            }
            parsed.sort_by_key(|i| i.priority);
            return parsed;
        }
    }
    vec![default_github_index(), default_builtin_index()]
}

fn market_net_guard_policy() -> NetGuardPolicy {
    NetGuardPolicy::global_for(agistack_net_guard::NetworkPurpose::Market)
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
#[path = "market_tests.rs"]
mod tests;

#[cfg(test)]
mod local_tests;
