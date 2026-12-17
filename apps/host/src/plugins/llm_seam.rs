//! Thin Host capability seam (`host.llm.op`) exposing `agistack_llm::ModelsDevRegistry`,
//! encrypted Vault provider keys, and live `HarnessRuntime::rebind_model` to the
//! portable `agistack.llm-router` `wasm_module` plugin.

use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_harness::HarnessRuntime;
use agistack_llm::{
    build_surface_model_with_media, echo::LocalEchoModel, ImageBlobResolver, LlmProviderConfig,
    ModelsDevCatalog, ModelsDevRegistry, DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
};
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_LLM_OP: &str = "host.llm.op";
const LLM_PLUGIN_ID: &str = "agistack.llm-router";
const LLM_SECRET_TENANT: &str = "default";

#[derive(Clone)]
struct ActiveLlmState {
    provider: String,
    model: String,
    base_url: String,
}

fn provider_secret_key(canonical: &str) -> String {
    let sanitized: String = canonical
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("provider.{sanitized}.api_key")
}

fn build_live_model(
    catalog: &ModelsDevCatalog,
    provider_id: &str,
    model_override: Option<&str>,
    base_url_override: Option<&str>,
    api_key: &str,
    allow_loopback: bool,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
) -> Result<(String, String, String, Arc<dyn SurfaceModelPort>), String> {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    if canonical == "local" || canonical == "echo" {
        return Ok((
            "local".into(),
            model_override
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("echo")
                .to_string(),
            String::new(),
            Arc::new(LocalEchoModel),
        ));
    }

    let (resolved_model, resolved_base, mut cfg) = if let Some(provider) =
        catalog.providers.get(&canonical)
    {
        let resolved =
            provider.build_provider_config(api_key, model_override, base_url_override)?;
        (
            resolved.model_id,
            resolved.config.base_url.clone(),
            resolved.config,
        )
    } else {
        let base = base_url_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("unknown provider '{canonical}' requires a custom base_url"))?
            .to_string();
        let model = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();
        let mut cfg = LlmProviderConfig::openai_compatible(&base, api_key, &model);
        cfg.default_max_tokens = Some(8192);
        cfg.stream_idle_timeout_secs = DEFAULT_STREAM_IDLE_TIMEOUT_SECS;
        cfg.allow_loopback = allow_loopback;
        (model, base, cfg)
    };

    cfg.allow_loopback = allow_loopback;
    let port = build_surface_model_with_media(cfg, image_resolver).map_err(|e| e.to_string())?;
    Ok((canonical, resolved_model, resolved_base, port))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register_host_llm_seam(
    manager: &Arc<PluginManager>,
    models_registry: Arc<ModelsDevRegistry>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    harness: Arc<HarnessRuntime>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
    is_cloud: bool,
) {
    let active = Arc::new(RwLock::new(ActiveLlmState {
        provider: default_provider,
        model: default_model,
        base_url: default_base_url,
    }));
    let allow_loopback = !is_cloud;
    let kernel = manager.kernel().clone();

    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_LLM_OP,
        Arc::new(move |env| {
            let registry = Arc::clone(&models_registry);
            let active = Arc::clone(&active);
            let harness = Arc::clone(&harness);
            let image_resolver = image_resolver.clone();
            let kernel = kernel.clone();
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "route" => {
                        let method = env
                            .payload
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET");
                        let path = env
                            .payload
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let body = env
                            .payload
                            .get("body")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        match (method, path) {
                            ("GET", "/status") => {
                                let state = active.read().map(|g| g.clone()).map_err(|_| {
                                    RuntimeError::Other("llm state poisoned".into())
                                })?;
                                let sync = registry.status();
                                let secret_key = provider_secret_key(&state.provider);
                                let has_key = match kernel.secret_port() {
                                    Some(vault) => vault
                                        .get_secret(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &secret_key)
                                        .await
                                        .ok()
                                        .flatten()
                                        .is_some_and(|v| !v.trim().is_empty()),
                                    None => false,
                                };
                                Ok(json!({
                                    "provider": state.provider,
                                    "model": state.model,
                                    "base_url": state.base_url,
                                    "has_key": has_key,
                                    "catalog_source": sync.source,
                                    "provider_count": sync.provider_count,
                                    "model_count": sync.model_count,
                                }))
                            }
                            ("GET", "/catalog") => {
                                let snap = registry.snapshot();
                                let vault = kernel.secret_port();
                                let mut providers = Vec::with_capacity(snap.providers.len());
                                for p in snap.providers.values() {
                                    let has_key = match &vault {
                                        Some(v) => v
                                            .get_secret(
                                                LLM_SECRET_TENANT,
                                                LLM_PLUGIN_ID,
                                                &provider_secret_key(&p.id),
                                            )
                                            .await
                                            .ok()
                                            .flatten()
                                            .is_some_and(|s| !s.trim().is_empty()),
                                        None => false,
                                    };
                                    providers.push(json!({
                                        "id": p.id,
                                        "name": p.display_name(),
                                        "env": p.env,
                                        "has_key": has_key,
                                        "model_count": p.models.len(),
                                    }));
                                }
                                Ok(json!({ "providers": providers }))
                            }
                            ("GET", p) if p.starts_with("/catalog/providers/") => {
                                let pid = p.trim_start_matches("/catalog/providers/");
                                let snap = registry.snapshot();
                                let provider = snap.providers.get(pid).ok_or_else(|| {
                                    RuntimeError::Other(format!("provider not found: {pid}"))
                                })?;
                                let models: Vec<Value> = provider
                                    .models
                                    .values()
                                    .map(|m| json!({ "id": m.id, "name": m.display_name() }))
                                    .collect();
                                Ok(json!({
                                    "id": provider.id,
                                    "name": provider.display_name(),
                                    "models": models,
                                }))
                            }
                            ("GET", "/catalog/models") => {
                                let snap = registry.snapshot();
                                let models: Vec<Value> = snap
                                    .models
                                    .values()
                                    .take(200)
                                    .map(|m| json!({ "id": m.id, "name": m.name }))
                                    .collect();
                                Ok(json!({ "models": models }))
                            }
                            ("POST", "/catalog/refresh") => {
                                let _ = registry.refresh().await;
                                let status = registry.status();
                                Ok(json!({
                                    "source": status.source,
                                    "provider_count": status.provider_count,
                                    "model_count": status.model_count,
                                    "last_error": status.last_error,
                                }))
                            }
                            ("POST", "/configure") => {
                                let raw_provider = body
                                    .get("provider")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                    .ok_or_else(|| {
                                        RuntimeError::Other("provider is required".into())
                                    })?;
                                let canonical =
                                    ModelsDevCatalog::canonical_provider_id(raw_provider);
                                let model_opt = body
                                    .get("model")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let base_url_opt = body
                                    .get("base_url")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());
                                let incoming_key = body
                                    .get("api_key")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty());

                                let secret_key = provider_secret_key(&canonical);
                                let effective_key = if let Some(key) = incoming_key {
                                    if let Some(vault) = kernel.secret_port() {
                                        vault
                                            .set_secret(
                                                LLM_SECRET_TENANT,
                                                LLM_PLUGIN_ID,
                                                &secret_key,
                                                key,
                                            )
                                            .await
                                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                    }
                                    key.to_string()
                                } else if let Some(vault) = kernel.secret_port() {
                                    vault
                                        .get_secret(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &secret_key)
                                        .await
                                        .ok()
                                        .flatten()
                                        .unwrap_or_default()
                                } else {
                                    String::new()
                                };

                                let snap = registry.snapshot();
                                let (provider, model, base_url, port) = build_live_model(
                                    &snap,
                                    &canonical,
                                    model_opt,
                                    base_url_opt,
                                    &effective_key,
                                    allow_loopback,
                                    image_resolver.clone(),
                                )
                                .map_err(RuntimeError::Other)?;

                                let enable_intel = provider != "local";
                                harness.rebind_model(
                                    provider.clone(),
                                    model.clone(),
                                    port,
                                    enable_intel,
                                );
                                if let Ok(mut guard) = active.write() {
                                    guard.provider = provider.clone();
                                    guard.model = model.clone();
                                    guard.base_url = base_url.clone();
                                }
                                Ok(json!({
                                    "provider": provider,
                                    "model": model,
                                    "base_url": base_url,
                                    "has_key": !effective_key.is_empty(),
                                    "configured": true,
                                }))
                            }
                            ("POST", "/test") => {
                                let state = active.read().map(|g| g.clone()).map_err(|_| {
                                    RuntimeError::Other("llm state poisoned".into())
                                })?;
                                let provider = body
                                    .get("provider")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or(&state.provider);
                                let model_opt = body
                                    .get("model")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                    .or(Some(state.model.as_str()));
                                let base_opt = body
                                    .get("base_url")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                    .or_else(|| {
                                        (!state.base_url.is_empty())
                                            .then_some(state.base_url.as_str())
                                    });
                                let canonical = ModelsDevCatalog::canonical_provider_id(provider);
                                let key = body
                                    .get("api_key")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                let resolved_key = match key {
                                    Some(k) => k,
                                    None => match kernel.secret_port() {
                                        Some(v) => v
                                            .get_secret(
                                                LLM_SECRET_TENANT,
                                                LLM_PLUGIN_ID,
                                                &provider_secret_key(&canonical),
                                            )
                                            .await
                                            .ok()
                                            .flatten()
                                            .unwrap_or_default(),
                                        None => String::new(),
                                    },
                                };
                                let snap = registry.snapshot();
                                match build_live_model(
                                    &snap,
                                    &canonical,
                                    model_opt,
                                    base_opt,
                                    &resolved_key,
                                    allow_loopback,
                                    image_resolver.clone(),
                                ) {
                                    Ok((p, m, _, _)) => Ok(json!({
                                        "ok": true,
                                        "provider": p,
                                        "model": m,
                                    })),
                                    Err(err) => Ok(json!({
                                        "ok": false,
                                        "error": err,
                                    })),
                                }
                            }
                            ("DELETE", p)
                                if p.starts_with("/providers/") && p.ends_with("/key") =>
                            {
                                let pid =
                                    p.trim_start_matches("/providers/").trim_end_matches("/key");
                                let canonical = ModelsDevCatalog::canonical_provider_id(pid);
                                let deleted = match kernel.secret_port() {
                                    Some(v) => v
                                        .delete_secret(
                                            LLM_SECRET_TENANT,
                                            LLM_PLUGIN_ID,
                                            &provider_secret_key(&canonical),
                                        )
                                        .await
                                        .unwrap_or(false),
                                    None => false,
                                };
                                Ok(json!({ "provider": canonical, "deleted": deleted }))
                            }
                            ("GET", "/network-policy") => Ok(json!({ "rules": [] })),
                            ("PUT", "/network-policy") => Ok(json!({ "updated": true })),
                            ("POST", "/network-policy/check") => Ok(json!({ "allowed": true })),
                            _ => Err(RuntimeError::Other(format!("not found: {method} {path}"))),
                        }
                    }
                    "bot_models" => {
                        let state = active
                            .read()
                            .map(|g| g.clone())
                            .map_err(|_| RuntimeError::Other("llm state poisoned".into()))?;
                        Ok(json!({
                            "active_provider": state.provider,
                            "active_model": state.model,
                        }))
                    }
                    "bot_generate" => Ok(json!({ "text": "" })),
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.llm.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
