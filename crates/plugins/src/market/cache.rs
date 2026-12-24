//! Sources never share cache entries or in-flight requests based on display ID.
//! A replacement fences late completions, including an A -> B -> A change.
use super::*;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use tokio::sync::OnceCell;

type CachedPayload = (
    Vec<MarketPluginSummary>,
    Vec<crate::compat_resolver::HostReleaseBaseline>,
);
type Response = Result<CachedPayload, String>;
type Flight = OnceCell<Response>;

#[derive(Default)]
pub(super) struct Requests {
    generation: AtomicU64,
    flights: Mutex<BTreeMap<(u64, PathBuf), Weak<Flight>>>,
}

impl Requests {
    pub(super) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
    fn flight(&self, generation: u64, path: &Path) -> Result<Arc<Flight>, String> {
        let mut flights = self
            .flights
            .lock()
            .map_err(|_| "index coordination unavailable")?;
        flights.retain(|_, v| v.strong_count() > 0);
        let entry = flights.entry((generation, path.to_owned())).or_default();
        if let Some(flight) = entry.upgrade() {
            return Ok(flight);
        }
        let flight = Arc::new(OnceCell::new());
        *entry = Arc::downgrade(&flight);
        Ok(flight)
    }
}

pub(super) fn allows_stale_fallback(err: &str) -> bool {
    !err.contains("signature")
        && !err.contains("$.schema_version")
        && !err.contains("$.version")
        && !err.contains("unsupported index")
        && !err.contains("unsupported v2 index")
}

impl PluginMarketService {
    pub(crate) fn cache_path(&self, idx: &MarketIndexConfig) -> PathBuf {
        let identity = serde_json::to_vec(&(&idx.id, idx.kind, &idx.url, &idx.public_key))
            .expect("serializable index config");
        let digest = crate::market_download::sha256_hex(&identity);
        self.cache_dir.join(format!("{digest}.json"))
    }

    pub(super) async fn cached_index(
        &self,
        idx: &MarketIndexConfig,
        refresh: bool,
    ) -> Result<
        (
            Vec<MarketPluginSummary>,
            Vec<crate::compat_resolver::HostReleaseBaseline>,
            Vec<String>,
        ),
        String,
    > {
        self.cached_index_with_policy(idx, refresh, market_net_guard_policy())
            .await
    }

    pub(super) async fn cached_index_with_policy(
        &self,
        idx: &MarketIndexConfig,
        refresh: bool,
        policy: NetGuardPolicy,
    ) -> Result<
        (
            Vec<MarketPluginSummary>,
            Vec<crate::compat_resolver::HostReleaseBaseline>,
            Vec<String>,
        ),
        String,
    > {
        let generation = self.requests.generation.load(Ordering::Acquire);
        let path = self.cache_path(idx);
        let now = now_epoch_secs();
        let cached = crate::agipkg::read_file(&path, MARKET_MAX_INDEX_BYTES as u64 * 4)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CachedIndexFile>(&bytes).ok())
            .filter(|c| {
                c.fetched_at_secs <= now
                    && c.items.iter().all(|p| {
                        p.index_id == idx.id && crate::market_parsers::valid_remote_item(p)
                    })
            });
        if !refresh {
            if let Some(c) = cached
                .as_ref()
                .filter(|c| now - c.fetched_at_secs < CACHE_TTL_SECS)
            {
                let _guard = self.current(idx, generation)?;
                return Ok((c.items.clone(), c.host_releases.clone(), Vec::new()));
            }
        }
        let flight = self.requests.flight(generation, &path)?;
        let result = flight
            .get_or_init(|| async {
                let (items, host_releases) =
                    self.fetch_remote_index_with_baselines(idx, policy).await?;
                let _guard = self.current(idx, generation)?;
                let record = CachedIndexFile {
                    fetched_at_secs: now_epoch_secs(),
                    items: items.clone(),
                    host_releases: host_releases.clone(),
                };
                if let Ok(data) = serde_json::to_vec(&record) {
                    let _ = std::fs::create_dir_all(&self.cache_dir);
                    let _ = crate::agipkg::write_atomic(&path, &data);
                }
                Ok((items, host_releases))
            })
            .await
            .clone();
        let _guard = self.current(idx, generation)?;
        match result {
            Ok((items, host_releases)) => Ok((items, host_releases, Vec::new())),
            Err(err) if !refresh && allows_stale_fallback(&err) => {
                // Stale hits remain usable, but misses cannot establish absence.
                let Some(cached) = cached else {
                    return Err(err);
                };
                let warning = format!("index '{}' unavailable: {err}", idx.id);
                Ok((cached.items, cached.host_releases, vec![warning]))
            }
            Err(err) => Err(err),
        }
    }

    fn current(
        &self,
        idx: &MarketIndexConfig,
        generation: u64,
    ) -> Result<std::sync::RwLockReadGuard<'_, Vec<MarketIndexConfig>>, String> {
        let guard = self
            .indexes
            .read()
            .map_err(|_| "market settings unavailable")?;
        if self.requests.generation.load(Ordering::Acquire) != generation
            || !guard.contains(idx)
            || !idx.enabled
        {
            return Err("market source changed during fetch".into());
        }
        Ok(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacing_the_source_fences_late_results_and_isolates_cache() {
        let temp = tempfile::tempdir().unwrap();
        let market = PluginMarketService::open(temp.path());
        let a = default_github_index();
        let mut b = a.clone();
        b.url = "https://example.org/replacement.json".into();
        let path = market.cache_path(&a);
        assert_ne!(path, market.cache_path(&b));
        let f = market.requests.flight(0, &path).unwrap();
        assert!(Arc::ptr_eq(&f, &market.requests.flight(0, &path).unwrap()));
        market.replace_indexes(vec![b]).unwrap();
        market.replace_indexes(vec![a.clone()]).unwrap();
        assert!(market.current(&a, 0).is_err());
        assert!(!Arc::ptr_eq(&f, &market.requests.flight(2, &path).unwrap()));
        let mut rotated = a;
        rotated.public_key = Some("different".into());
        assert_ne!(path, market.cache_path(&rotated));
    }
}
