//! Resolve legacy settings and operator defaults with the same model builder
//! used for hot reconfiguration. No credentials are written during discovery.
use crate::plugin::llm_secrets::{
    build_model_from_settings_via_host, resolve_provider_api_key_via_host, HostModelBuildContext,
    ProviderKeys,
};
use crate::plugin::ordered_catalog_provider_ids;
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_llm::{
    build_surface_model_with_media, echo::LocalEchoModel, ImageBlobResolver, ModelsDevCatalog,
    NetworkPolicy,
};
use serde_json::Value;
use std::sync::Arc;

pub struct InitialModelSelection {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub port: Arc<dyn SurfaceModelPort>,
    pub enable_llm_intel: bool,
}

pub async fn select_initial_model(
    legacy: Option<&Value>,
    keys: &dyn ProviderKeys,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    catalog: &ModelsDevCatalog,
    allow_loopback: bool,
) -> InitialModelSelection {
    let explicit_provider = std::env::var("LLM_PROVIDER").ok();
    let explicit_model = std::env::var("LLM_MODEL").ok();
    let explicit_base_url = std::env::var("LLM_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let saved = legacy.map(|value| {
        (
            value["provider"].as_str().unwrap_or("local"),
            value["model"].as_str().unwrap_or_default(),
            value["base_url"].as_str().map(str::trim),
        )
    });
    let configured = explicit_provider.as_deref().map(|provider| {
        (
            provider,
            explicit_model.as_deref().unwrap_or_default(),
            explicit_base_url.as_deref(),
        )
    });
    let network = NetworkPolicy::default();
    for (name, requested, base) in saved.into_iter().chain(configured) {
        let ctx = HostModelBuildContext {
            host: keys,
            image_resolver: image_resolver.clone(),
            catalog,
            allow_loopback,
            network: &network,
        };
        if let Ok(binding) =
            build_model_from_settings_via_host(name, requested, base, None, ctx).await
        {
            let (provider, model, port, enable_llm_intel) = binding.selection;
            let base_url = if matches!(provider.as_str(), "local" | "auto") {
                String::new()
            } else {
                base.unwrap_or_default().to_owned()
            };
            return InitialModelSelection {
                provider,
                model,
                base_url,
                port,
                enable_llm_intel,
            };
        }
    }

    for pid in ordered_catalog_provider_ids(catalog) {
        let Some(prov) = catalog.provider(&pid) else {
            continue;
        };
        if !prov.is_runtime_supported() || prov.needs_base_url() {
            continue;
        }
        if let Some((key, _, _)) = resolve_provider_api_key_via_host(keys, &prov.id, catalog).await
        {
            if let Ok(resolved) = prov.build_provider_config(
                key,
                explicit_model.as_deref(),
                explicit_base_url.as_deref(),
            ) {
                let cfg = resolved.config.with_allow_loopback(allow_loopback);
                if let Ok(port) = build_surface_model_with_media(cfg, image_resolver.clone()) {
                    return InitialModelSelection {
                        provider: resolved.provider_id,
                        model: resolved.model_id,
                        base_url: explicit_base_url.clone().unwrap_or_default(),
                        port,
                        enable_llm_intel: true,
                    };
                }
            }
        }
    }

    InitialModelSelection {
        provider: "local".into(),
        model: "echo".into(),
        base_url: String::new(),
        port: Arc::new(LocalEchoModel),
        enable_llm_intel: false,
    }
}
