//! Live + disk-cached + offline-fallback `models.dev` catalog registry.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agistack_net_guard::{
    read_response_text_strict, validate_url_static, NetGuardPolicy, ValidatedHttpClient,
};
use serde::{Deserialize, Serialize};

use crate::config::DEFAULT_CONNECT_TIMEOUT_SECS;

use super::{
    ModelsDevCatalog, ModelsDevProvider, ResolvedModelConfig, DEFAULT_MODELS_DEV_BASE_URL,
    MODELS_DEV_API_PATH, MODELS_DEV_CACHE_TTL_MS, MODELS_DEV_CATALOG_PATH, MODELS_DEV_MODELS_PATH,
};

const MODELS_DEV_FETCH_TIMEOUT_SECS: u64 = 20;
const MODELS_DEV_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsDevSyncStatus {
    /// `"live" | "cache" | "builtin"`
    pub source: String,
    pub base_url: String,
    pub synced_at_ms: Option<i64>,
    pub provider_count: usize,
    pub model_count: usize,
    pub canonical_model_count: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedCatalogEnvelope {
    synced_at_ms: i64,
    base_url: String,
    catalog: ModelsDevCatalog,
}

struct RegistryState {
    catalog: Arc<ModelsDevCatalog>,
    source: String,
    base_url: String,
    last_sync: Option<(String, i64)>,
    last_error: Option<String>,
}

impl RegistryState {
    // Keep the last usable snapshot offline, but only reuse its freshness for
    // the source that actually served it. Profiles restore the URL after boot.
    fn synced_at_ms(&self) -> Option<i64> {
        self.last_sync
            .as_ref()
            .filter(|(url, _)| url == &self.base_url)
            .map(|(_, timestamp)| *timestamp)
    }
}

/// Live + disk-cached + offline-fallback `models.dev` catalog registry.
pub struct ModelsDevRegistry {
    allow_loopback: bool,
    cache_path: Option<PathBuf>,
    state: RwLock<RegistryState>,
}

impl ModelsDevRegistry {
    pub fn new(cache_path: Option<PathBuf>, base_url: Option<String>) -> Self {
        let resolved_base = base_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("AGISTACK_MODELS_DEV_URL")
                    .ok()
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| DEFAULT_MODELS_DEV_BASE_URL.to_string());

        let (catalog, source, last_sync) = cache_path
            .as_deref()
            .and_then(load_cached_catalog)
            .map(|env| {
                (
                    Arc::new(env.catalog),
                    "cache".to_string(),
                    Some((env.base_url, env.synced_at_ms)),
                )
            })
            .unwrap_or_else(|| (ModelsDevCatalog::builtin(), "builtin".to_string(), None));

        Self {
            allow_loopback: false,
            cache_path,
            state: RwLock::new(RegistryState {
                catalog,
                source,
                base_url: resolved_base,
                last_sync,
                last_error: None,
            }),
        }
    }

    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.allow_loopback = allow;
        self
    }

    pub fn builtin_only() -> Self {
        Self::new(None, None)
    }

    pub fn snapshot(&self) -> Arc<ModelsDevCatalog> {
        self.state
            .read()
            .map(|g| Arc::clone(&g.catalog))
            .unwrap_or_else(|_| ModelsDevCatalog::builtin())
    }

    pub fn base_url(&self) -> String {
        self.state
            .read()
            .map(|g| g.base_url.clone())
            .unwrap_or_else(|_| DEFAULT_MODELS_DEV_BASE_URL.to_string())
    }

    fn net_guard_policy(&self) -> NetGuardPolicy {
        let mut base = NetGuardPolicy::global();
        if self.allow_loopback {
            base.allow_loopback = true;
        }
        base.with_connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
            .with_timeout(Duration::from_secs(MODELS_DEV_FETCH_TIMEOUT_SECS))
            .with_max_response_bytes(MODELS_DEV_MAX_RESPONSE_BYTES)
            .with_user_agent(concat!("agistack-llm/", env!("CARGO_PKG_VERSION")))
    }

    /// Check a prospective catalog URL without changing the live registry.
    pub fn validate_base_url(&self, base_url: &str) -> Result<(), String> {
        let clean = base_url.trim().trim_end_matches('/');
        if clean.is_empty() {
            return Err("base_url must not be empty".to_string());
        }
        let parsed =
            validate_url_static(clean, &self.net_guard_policy()).map_err(|e| e.to_string())?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("catalog URLs cannot include credentials".into());
        }
        Ok(())
    }

    pub fn try_set_base_url(&self, base_url: &str) -> Result<(), String> {
        self.validate_base_url(base_url)?;
        let mut state = self
            .state
            .write()
            .map_err(|_| "catalog registry unavailable")?;
        let url = base_url.trim().trim_end_matches('/');
        if state.base_url != url {
            state.base_url = url.to_string();
            state.last_error = None;
        }
        Ok(())
    }

    pub fn set_base_url(&self, base_url: &str) {
        let _ = self.try_set_base_url(base_url);
    }

    pub fn status(&self) -> ModelsDevSyncStatus {
        match self.state.read() {
            Ok(g) => ModelsDevSyncStatus {
                source: g.source.clone(),
                base_url: g.base_url.clone(),
                synced_at_ms: g.synced_at_ms(),
                provider_count: g.catalog.providers.len(),
                model_count: g.catalog.total_model_count(),
                canonical_model_count: g.catalog.models.len(),
                last_error: g.last_error.clone(),
            },
            Err(_) => {
                let c = ModelsDevCatalog::builtin();
                ModelsDevSyncStatus {
                    source: "builtin".into(),
                    base_url: DEFAULT_MODELS_DEV_BASE_URL.into(),
                    synced_at_ms: None,
                    provider_count: c.providers.len(),
                    model_count: c.total_model_count(),
                    canonical_model_count: c.models.len(),
                    last_error: Some("catalog lock poisoned".into()),
                }
            }
        }
    }

    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        let Ok(g) = self.state.read() else {
            return false;
        };
        match g.synced_at_ms() {
            Some(ts) => now_ms.saturating_sub(ts) > MODELS_DEV_CACHE_TTL_MS,
            None => true,
        }
    }

    /// Fetch latest metadata from `models.dev` (`catalog.json?type=all`, falling back
    /// to `api.json?type=all` + `models.json?type=all`), atomically persist to disk cache,
    /// and hot-swap the active catalog.
    pub async fn refresh(&self) -> Result<ModelsDevSyncStatus, String> {
        self.refresh_with_base_url(None).await
    }

    /// Fetch latest metadata from `candidate_base_url` (or the current `base_url` when `None`),
    /// validating against `NetGuardPolicy` and committing `base_url` ONLY after the guarded
    /// request and catalog parse succeed.
    pub async fn refresh_with_base_url(
        &self,
        candidate_base_url: Option<&str>,
    ) -> Result<ModelsDevSyncStatus, String> {
        let original = self.base_url();
        let target_base_url = candidate_base_url
            .map(|s| s.trim().trim_end_matches('/'))
            .filter(|s| !s.is_empty())
            .unwrap_or(&original);
        let fetched = match self.validate_base_url(target_base_url) {
            Ok(()) => self.fetch_remote_catalog(target_base_url).await,
            Err(err) => Err(err),
        };

        let now_ms = current_time_ms();
        let catalog = {
            let mut state = self
                .state
                .write()
                .map_err(|_| "catalog registry unavailable")?;
            // A settings change during the fetch wins over the stale response.
            if state.base_url != original {
                return Err("catalog URL changed during refresh".into());
            }
            let catalog =
                Arc::new(fetched.inspect_err(|err| state.last_error = Some(err.clone()))?);
            state.base_url = target_base_url.to_string();
            state.catalog = Arc::clone(&catalog);
            state.source = "live".to_string();
            state.last_sync = Some((target_base_url.to_string(), now_ms));
            state.last_error = None;
            catalog
        };
        if let Some(path) = &self.cache_path {
            let envelope = CachedCatalogEnvelope {
                synced_at_ms: now_ms,
                base_url: target_base_url.to_string(),
                catalog: (*catalog).clone(),
            };
            if let Err(err) = save_cached_catalog(path, &envelope) {
                tracing::warn!(error = %err, "failed to persist models.dev cache");
            }
        }
        Ok(self.status())
    }

    async fn fetch_remote_catalog(&self, base_url: &str) -> Result<ModelsDevCatalog, String> {
        let base = base_url.trim_end_matches('/');

        // Allow direct JSON URL override (e.g., https://mirror.internal/api.json?type=all).
        if base.ends_with(".json") || base.contains(".json?") {
            let text = self.fetch_text(base).await?;
            return ModelsDevCatalog::from_json_str(&text);
        }

        // 1. Prefer combined catalog.json?type=all (providers + canonical models in 1 request).
        let catalog_url = format!("{base}{MODELS_DEV_CATALOG_PATH}");
        match self.fetch_text(&catalog_url).await {
            Ok(text) => {
                if let Ok(parsed) = ModelsDevCatalog::from_json_str(&text) {
                    return Ok(parsed);
                }
            }
            Err(err) if err.contains("SSRF_DENIED") => return Err(err),
            Err(_) => {}
        }

        // 2. Fall back to api.json?type=all (plus best-effort models.json?type=all).
        let api_url = format!("{base}{MODELS_DEV_API_PATH}");
        let api_text = self.fetch_text(&api_url).await?;
        let mut parsed = ModelsDevCatalog::from_json_str(&api_text)?;

        let models_url = format!("{base}{MODELS_DEV_MODELS_PATH}");
        if let Ok(models_text) = self.fetch_text(&models_url).await {
            let _ = parsed.merge_models_json(&models_text);
        }

        Ok(parsed)
    }

    async fn fetch_text(&self, url: &str) -> Result<String, String> {
        let (http, parsed) = ValidatedHttpClient::new(self.net_guard_policy())
            .prepare_url(url)
            .await
            .map_err(|e| format!("failed to fetch {url}: {e}"))?;
        let resp = http
            .get(parsed)
            .send()
            .await
            .map_err(|e| format!("failed to fetch {url}: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("GET {url} returned HTTP {}", status.as_u16()));
        }
        read_response_text_strict(resp, MODELS_DEV_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| format!("failed to read body from {url}: {e}"))
    }

    /// Resolve an `LlmProviderConfig` directly from the catalog for any `models.dev` provider.
    pub fn resolve_provider_config(
        &self,
        provider_id: &str,
        model_override: Option<&str>,
        base_url_override: Option<&str>,
        api_key: &str,
    ) -> Result<ResolvedModelConfig, String> {
        let catalog = self.snapshot();
        let provider = catalog
            .provider(provider_id)
            .ok_or_else(|| format!("provider '{provider_id}' not found in models.dev catalog"))?;
        provider.build_provider_config(api_key, model_override, base_url_override)
    }

    /// Check all declared `env` variable names for a provider in the catalog.
    pub fn find_env_api_key(&self, provider_id: &str) -> Option<(String, String)> {
        let catalog = self.snapshot();
        let provider = catalog.provider(provider_id)?;
        find_env_key_for_provider(provider)
    }
}

/// Inspect process environment variables declared by a `models.dev` provider's `env` list.
pub fn find_env_key_for_provider(provider: &ModelsDevProvider) -> Option<(String, String)> {
    for env_name in &provider.env {
        if let Ok(val) = std::env::var(env_name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some((env_name.clone(), trimmed.to_string()));
            }
        }
    }
    None
}

fn load_cached_catalog(path: &Path) -> Option<CachedCatalogEnvelope> {
    let raw = std::fs::read_to_string(path).ok()?;
    if let Ok(mut env) = serde_json::from_str::<CachedCatalogEnvelope>(&raw) {
        env.catalog.normalize_ids();
        if !env.catalog.providers.is_empty() {
            return Some(env);
        }
    }
    // Also tolerate raw models.dev api.json / catalog.json dropped manually at cache path.
    let catalog = ModelsDevCatalog::from_json_str(&raw).ok()?;
    Some(CachedCatalogEnvelope {
        synced_at_ms: current_time_ms(),
        base_url: DEFAULT_MODELS_DEV_BASE_URL.to_string(),
        catalog,
    })
}

fn save_cached_catalog(path: &Path, envelope: &CachedCatalogEnvelope) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create cache dir {}: {e}", parent.display()))?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let body =
        serde_json::to_vec(envelope).map_err(|e| format!("serialize models.dev cache: {e}"))?;
    std::fs::write(&tmp_path, body)
        .map_err(|e| format!("write temp cache {}: {e}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path).map_err(|e| format!("replace cache {}: {e}", path.display()))
}

pub fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;
    use crate::models_dev::ModelsDevModel;
    use std::collections::BTreeMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn builtin_deepseek_flash_accepts_images_in_provider_and_canonical_search() {
        let catalog = ModelsDevCatalog::builtin();
        let provider = catalog.provider("deepseek").unwrap();
        let resolved = provider
            .build_provider_config("test", Some("deepseek-flash"), None)
            .unwrap();
        assert_eq!(resolved.config.kind, ProviderKind::DeepSeek);
        assert_eq!(resolved.config.default_model, "deepseek-flash");
        let model = resolved.model_meta.unwrap();
        assert!(model.supports_vision() && model.attachment && model.tool_call);
        let canonical_id = model.canonical_model_id.unwrap();
        assert_eq!(canonical_id, "deepseek/deepseek-v4.1-flash-1214");
        assert!(catalog.models.contains_key(&canonical_id));
        let results = catalog.search_canonical_models(Some(&canonical_id), true, true, false, 10);
        assert!(results.iter().any(|entry| {
            entry.id == canonical_id
                && entry.attachment
                && entry.offerings.iter().any(|offering| {
                    offering.provider_id == "deepseek" && offering.model_id == "deepseek-flash"
                })
        }));
        let pinned = "deepseek-v4.1-flash-1017";
        let previous = provider
            .build_provider_config("test", Some(pinned), None)
            .unwrap();
        assert_eq!(previous.config.default_model, pinned);
    }

    #[test]
    fn builtin_catalog_loads_major_providers_and_resolves_configs_with_api_key_only() {
        let catalog = ModelsDevCatalog::builtin();
        assert!(catalog.providers.len() >= 18);
        assert!(catalog.total_model_count() >= 25);

        for pid in [
            "openai",
            "anthropic",
            "google",
            "gemini",
            "deepseek",
            "openrouter",
            "groq",
            "xai",
            "mistral",
            "moonshotai",
            "zhipuai",
            "alibaba",
            "minimax",
            "togetherai",
            "fireworks-ai",
            "siliconflow",
            "cerebras",
            "deepinfra",
            "perplexity",
            "cohere",
            "volcengine",
        ] {
            let prov = catalog
                .provider(pid)
                .unwrap_or_else(|| panic!("missing builtin provider '{pid}'"));
            assert!(
                prov.is_runtime_supported(),
                "provider '{pid}' should be runtime supported"
            );
            let resolved = prov
                .build_provider_config("sk-test-key", None, None)
                .unwrap_or_else(|e| panic!("provider '{pid}' failed api-key-only resolve: {e}"));
            assert!(
                !resolved.model_id.is_empty(),
                "provider '{pid}' must auto-select a default model"
            );
            assert!(
                resolved.config.base_url.starts_with("http"),
                "provider '{pid}' must resolve a valid base_url"
            );
        }

        // Verify MiniMax routes through Anthropic Messages dialect with its custom base URL.
        let minimax = catalog.provider("minimax").unwrap();
        let mm_cfg = minimax.build_provider_config("mm-key", None, None).unwrap();
        assert_eq!(mm_cfg.config.kind, ProviderKind::Anthropic);
        assert_eq!(
            mm_cfg.config.base_url,
            "https://api.minimax.io/anthropic/v1"
        );

        // Verify alias `gemini` resolves cleanly to `google`.
        let gem = catalog.provider("gemini").unwrap();
        assert_eq!(gem.id, "google");
        assert!(gem.env.contains(&"GEMINI_API_KEY".to_string()));
    }

    #[test]
    fn parses_both_api_json_and_catalog_json_formats_tolerantly() {
        let api_json = r#"{
            "custom-gw": {
                "name": "Custom Gateway",
                "api": "https://gw.example.com/v1",
                "env": ["CUSTOM_GW_KEY"],
                "doc": "https://gw.example.com/docs",
                "models": {
                    "old-model": {
                        "name": "Old Model",
                        "status": "deprecated",
                        "tool_call": true,
                        "last_updated": "2026-09-01",
                        "limit": { "context": 128000, "output": 8192 },
                        "modalities": { "input": ["text"], "output": ["text"] }
                    },
                    "best-chat": {
                        "name": "Best Chat",
                        "canonical_model_id": "acme/best-chat",
                        "tool_call": true,
                        "reasoning": true,
                        "last_updated": "2026-06-01",
                        "limit": { "context": 256000, "output": 16384 },
                        "modalities": { "input": ["text", "image"], "output": ["text"] },
                        "unknown_future_field": { "nested": true }
                    }
                }
            }
        }"#;

        let catalog = ModelsDevCatalog::from_json_str(api_json).unwrap();
        let prov = catalog.provider("custom-gw").unwrap();
        assert_eq!(prov.id, "custom-gw");
        // Missing `npm` is tolerated and falls back to OpenAiCompatible when `api` is present.
        assert_eq!(prov.default_model_id().as_deref(), Some("best-chat"));
        let resolved = prov
            .build_provider_config("secret-123", None, None)
            .unwrap();
        assert_eq!(resolved.config.kind, ProviderKind::OpenAiCompatible);
        assert_eq!(resolved.config.base_url, "https://gw.example.com/v1");
        assert_eq!(resolved.config.default_max_tokens, Some(16_384));
        assert!(resolved.model_meta.as_ref().unwrap().supports_vision());

        // Canonical model search discovers provider offerings even from api.json alone.
        let found = catalog.search_canonical_models(Some("best"), true, true, true, 10);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "acme/best-chat");
        assert_eq!(found[0].lab.as_deref(), Some("acme"));
        assert_eq!(found[0].offerings.len(), 1);
    }

    #[test]
    fn placeholder_urls_report_unresolved_vars_unless_base_url_overridden() {
        let prov = ModelsDevProvider {
            id: "cloudflare-workers-ai".into(),
            name: "Cloudflare Workers AI".into(),
            npm: Some("@ai-sdk/openai-compatible".into()),
            api: Some(
                "https://api.cloudflare.com/client/v4/accounts/${CLOUDFLARE_ACCOUNT_ID}/ai/v1"
                    .into(),
            ),
            env: vec!["CLOUDFLARE_API_TOKEN".into()],
            doc: None,
            models: BTreeMap::from([(
                "cf-llama".into(),
                ModelsDevModel {
                    id: "cf-llama".into(),
                    name: "CF Llama".into(),
                    tool_call: true,
                    ..Default::default()
                },
            )]),
        };
        let err = prov
            .build_provider_config("tok", Some("cf-llama"), None)
            .unwrap_err();
        assert!(err.contains("CLOUDFLARE_ACCOUNT_ID"));

        let ok = prov
            .build_provider_config(
                "tok",
                Some("cf-llama"),
                Some("https://api.cloudflare.com/client/v4/accounts/acc123/ai/v1"),
            )
            .unwrap();
        assert_eq!(
            ok.config.base_url,
            "https://api.cloudflare.com/client/v4/accounts/acc123/ai/v1"
        );
    }

    #[tokio::test]
    async fn registry_refreshes_from_mock_http_server_and_persists_disk_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let body = r#"{
            "providers": {
                "acme-ai": {
                    "id": "acme-ai",
                    "name": "Acme AI Cloud",
                    "npm": "@ai-sdk/openai-compatible",
                    "api": "https://api.acme.example/v1",
                    "env": ["ACME_AI_KEY"],
                    "doc": "https://docs.acme.example/models",
                    "models": {
                        "acme-pro-2": {
                            "id": "acme-pro-2",
                            "name": "Acme Pro 2",
                            "canonical_model_id": "acme/pro-2",
                            "tool_call": true,
                            "reasoning": true,
                            "attachment": true,
                            "last_updated": "2026-11-01",
                            "cost": { "input": 1.2, "output": 4.8 },
                            "limit": { "context": 512000, "output": 32768 },
                            "modalities": { "input": ["text", "image"], "output": ["text"] }
                        }
                    }
                }
            },
            "models": {
                "acme/pro-2": {
                    "id": "acme/pro-2",
                    "name": "Acme Pro 2",
                    "description": "Flagship Acme reasoning model",
                    "tool_call": true,
                    "reasoning": true,
                    "limit": { "context": 512000, "output": 32768 }
                }
            }
        }"#;
        let response_body = body.to_string();

        let server = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),
                    response_body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let tmp_dir =
            std::env::temp_dir().join(format!("agistack-models-dev-test-{}", current_time_ms()));
        let cache_file = tmp_dir.join("models_dev_catalog.json");
        let base_url = format!("http://{addr}");

        let registry = ModelsDevRegistry::new(Some(cache_file.clone()), Some(base_url.clone()))
            .with_allow_loopback(true);
        assert_eq!(registry.status().source, "builtin");

        let status = registry.refresh().await.unwrap();
        assert_eq!(status.source, "live");
        assert_eq!(status.provider_count, 1);
        assert_eq!(status.model_count, 1);
        assert_eq!(status.canonical_model_count, 1);

        let resolved = registry
            .resolve_provider_config("acme-ai", None, None, "acme-secret-key")
            .unwrap();
        assert_eq!(resolved.model_id, "acme-pro-2");
        assert_eq!(resolved.config.base_url, "https://api.acme.example/v1");
        assert_eq!(resolved.config.default_max_tokens, Some(16_384));

        // Reloading a fresh registry from disk cache should immediately serve `acme-ai`.
        let reloaded = ModelsDevRegistry::new(Some(cache_file.clone()), Some(base_url.clone()))
            .with_allow_loopback(true);
        assert_eq!(reloaded.status().source, "cache");
        assert!(reloaded.snapshot().provider("acme-ai").is_some());

        // A fresh cache for one source must not suppress startup sync for another.
        let changed = "https://catalog.example";
        assert!(!reloaded.needs_refresh(current_time_ms()));
        reloaded.try_set_base_url(changed).unwrap();
        assert!(reloaded.needs_refresh(current_time_ms()));
        assert_eq!(reloaded.status().synced_at_ms, None);
        assert!(reloaded.snapshot().provider("acme-ai").is_some());
        let restarted = ModelsDevRegistry::new(Some(cache_file), Some(changed.into()))
            .with_allow_loopback(true);
        assert!(restarted.needs_refresh(current_time_ms()));
        // At startup the plugin can restore the configured URL after loading the cache.
        restarted.try_set_base_url(&base_url).unwrap();
        assert!(!restarted.needs_refresh(current_time_ms()));
        assert_eq!(restarted.status().synced_at_ms, status.synced_at_ms);

        server.abort();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn registry_refresh_cannot_overwrite_a_newer_catalog_url() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/catalog.json", listener.local_addr().unwrap());
        let registry = ModelsDevRegistry::new(None, Some(url)).with_allow_loopback(true);
        let initial = registry.snapshot();
        let changed = "https://catalog.example/api.json?type=all";
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_ne!(socket.read(&mut [0; 1024]).await.unwrap(), 0);
            registry.try_set_base_url(changed).unwrap();
            let body = r#"{"providers":{},"models":{}}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(registry.refresh(), serve);
        assert!(result.is_err());
        assert_eq!(registry.base_url(), changed);
        assert!(Arc::ptr_eq(&initial, &registry.snapshot()));
    }

    #[test]
    fn registry_rejects_embedded_credentials_in_public_catalog_urls() {
        let registry = ModelsDevRegistry::builtin_only();
        let error = registry
            .try_set_base_url("https://user:demo-marker@catalog.example")
            .unwrap_err();
        assert!(!error.contains("demo-marker"));
    }

    #[tokio::test]
    async fn registry_blocks_loopback_and_metadata_ssrf_under_strict_policy() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
                for bad in [
                    "http://127.0.0.1:8080",
                    "http://localhost:8080",
                    "http://169.254.169.254/latest/meta-data",
                    "http://10.0.0.1/catalog.json",
                    "http://[::ffff:127.0.0.1]:8080",
                ] {
                    let reg = ModelsDevRegistry::new(None, Some(bad.to_string()));
                    let err = reg.refresh().await.unwrap_err();
                    assert!(
                        err.contains("SSRF_DENIED"),
                        "expected SSRF_DENIED for {bad}, got {err}"
                    );
                }
            },
        )
        .await;
    }

    #[tokio::test]
    async fn refresh_with_base_url_and_try_set_base_url_never_poison_stored_url_on_failure() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
                let reg =
                    ModelsDevRegistry::new(None, Some(DEFAULT_MODELS_DEV_BASE_URL.to_string()));
                for bad in [
                    "http://127.0.0.1:8080",
                    "http://localhost:8080",
                    "http://169.254.169.254",
                    "file:///etc/passwd",
                ] {
                    let set_err = reg.try_set_base_url(bad).unwrap_err();
                    assert!(
                        set_err.contains("SSRF_DENIED"),
                        "try_set_base_url must reject {bad} with SSRF_DENIED, got {set_err}"
                    );
                    reg.set_base_url(bad);
                    assert_eq!(reg.base_url(), DEFAULT_MODELS_DEV_BASE_URL);

                    let ref_err = reg.refresh_with_base_url(Some(bad)).await.unwrap_err();
                    assert!(
                        ref_err.contains("SSRF_DENIED"),
                        "refresh_with_base_url must reject {bad} with SSRF_DENIED, got {ref_err}"
                    );
                    assert_eq!(
                        reg.status().base_url,
                        DEFAULT_MODELS_DEV_BASE_URL,
                        "failed refresh_with_base_url({bad}) must not poison base_url"
                    );
                }
            },
        )
        .await;
    }
}
