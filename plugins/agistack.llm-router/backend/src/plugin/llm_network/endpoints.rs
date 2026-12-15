//! Derive targets only from the active binding and configured providers.
//! The browser receives a normalized origin and opaque id, never a base URL.
use super::{stale, LlmRouteDeps, Response};
use crate::plugin::llm_secrets::{list_configured_providers_via_host, saved_provider_config};
use agistack_llm::LlmProviderConfig;
use agistack_llm_router_contracts::LlmNetworkEndpointDto as Endpoint;
use agistack_net_guard::{synthetic_dns_domain, url::Url};
use agistack_plugin_sdk::native::ScopedHostApi;
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;

pub(super) struct Target {
    pub endpoint: Endpoint,
    pub base_url: String,
    model: String,
    generation: u64,
}

pub(super) struct Targets(pub Vec<Target>);

pub(super) fn fingerprint(provider: &str, scheme: &str, host: &str, port: u16) -> String {
    let hash = Sha256::digest(format!("model-api\0{provider}\0{scheme}\0{host}\0{port}"));
    format!("{hash:x}")
}

impl Target {
    pub fn eligible(&self) -> bool {
        Url::parse(&self.base_url)
            .ok()
            .is_some_and(|url| synthetic_dns_domain(&url) == Some(self.endpoint.host.as_str()))
    }

    fn new(
        base_url: String,
        provider: &str,
        name: &str,
        model: &str,
        active: bool,
        generation: u64,
    ) -> Option<Self> {
        let url = Url::parse(&base_url).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let host = url.host_str()?.to_string();
        let scheme = url.scheme().to_owned();
        let port = url.port_or_known_default()?;
        let id = fingerprint(provider, &scheme, &host, port);
        let endpoint = Endpoint {
            id,
            name: name.into(),
            provider: provider.into(),
            host,
            port,
            scheme,
            active,
            available: true,
            enabled: false,
            source: "default".into(),
        };
        Some(Self {
            endpoint,
            base_url,
            model: model.into(),
            generation,
        })
    }

    pub async fn revalidate(&self, host: &ScopedHostApi, d: &LlmRouteDeps) -> Result<(), Response> {
        let now = Targets::saved(host, d).await.take(&self.endpoint.id)?;
        if now.base_url != self.base_url
            || now.generation != self.generation
            || now.model != self.model
        {
            return Err(stale());
        }
        Ok(())
    }

    // Fetch credentials only at the explicit probe step. A catalog refresh
    // must never silently direct a bound client's probe at a different origin.
    pub async fn probe_config(
        &self,
        host: &ScopedHostApi,
        d: &LlmRouteDeps,
    ) -> Result<Option<LlmProviderConfig>, Response> {
        self.revalidate(host, d).await?;
        let catalog = d.registry.snapshot();
        let Ok(cfg) = saved_provider_config(
            host,
            &catalog,
            &self.endpoint.provider,
            &self.model,
            Some(&self.base_url),
            d.allow_loopback,
        )
        .await
        else {
            return Ok(None);
        };
        if cfg.base_url != self.base_url
            || self.generation != d.committed_gen.load(Ordering::Acquire)
        {
            return Err(stale());
        }
        Ok(Some(cfg.with_network_policy(
            &self.endpoint.provider,
            &d.network.policy,
        )))
    }
}

impl Targets {
    pub fn take(self, id: &str) -> Result<Target, Response> {
        self.0
            .into_iter()
            .find(|t| t.endpoint.id == id)
            .ok_or_else(stale)
    }

    pub async fn saved(host: &ScopedHostApi, d: &LlmRouteDeps) -> Self {
        let (active, model, base, custom, generation) = {
            let _guard = d
                .rebind_commit_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (provider, model, _) = d
                .active_meta
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let base = d
                .bound_endpoint
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let custom = !d
                .active_base_url
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
            (
                provider,
                model,
                base,
                custom,
                d.committed_gen.load(Ordering::Acquire),
            )
        };
        let catalog = d.registry.snapshot();
        let mut targets = vec![];
        let name = catalog
            .provider(&active)
            .map(|p| p.display_name())
            .unwrap_or(&active);
        if let Some(t) = Target::new(base, &active, name, &model, true, generation) {
            targets.push(t);
        }
        for provider in list_configured_providers_via_host(host, &catalog).await {
            if provider == active && custom {
                continue;
            }
            let Some(p) = catalog.provider(&provider) else {
                continue;
            };
            // AutoBroker uses the default model; explicit Bot choices may use
            // an endpoint override from the same configured provider.
            let default = p.default_model_id();
            let overrides = p
                .models
                .iter()
                .filter(|(_, m)| {
                    m.is_chat_eligible()
                        && m.provider.as_ref().is_some_and(|over| over.api.is_some())
                })
                .map(|(id, _)| id);
            for id in default.iter().chain(overrides) {
                let Ok(ep) = p.resolve_endpoint(p.models.get(id), None) else {
                    continue;
                };
                if !ep.unresolved_placeholders.is_empty() {
                    continue;
                }
                if let Some(t) = Target::new(
                    ep.base_url,
                    &provider,
                    p.display_name(),
                    id,
                    false,
                    generation,
                ) {
                    if targets.iter().all(|prev| prev.endpoint.id != t.endpoint.id) {
                        targets.push(t);
                    }
                }
            }
        }
        Self(targets)
    }
}

pub(crate) async fn bind_known_probe(
    host: &ScopedHostApi,
    d: &LlmRouteDeps,
    provider: &str,
    cfg: LlmProviderConfig,
) -> LlmProviderConfig {
    let saved = Targets::saved(host, d).await;
    if saved
        .0
        .iter()
        .any(|t| t.endpoint.provider == provider && t.base_url == cfg.base_url)
    {
        cfg.with_network_policy(provider, &d.network.policy)
    } else {
        cfg
    }
}
