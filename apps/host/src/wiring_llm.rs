//! Live LLM, AutoBroker, models.dev catalog resolution, and embedding client wiring
//! with strict profile-scoped SSRF loopback rules.

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::EpochHeader;
use agistack_core::ports::EmbeddingPort;
use agistack_harness::AuditLogService;
use agistack_llm::{
    build_surface_model_with_media, find_env_key_for_provider, AutoBroker, HttpEmbeddingClient,
    ImageBlobResolver, LlmProviderConfig, LocalHashEmbedder, ModelTarget, ModelTargetMeta,
    ModelsDevCatalog, ModelsDevModel,
};
use agistack_vault_auth::ApplicationCredentialVault;

use crate::mock_model::LocalEchoModel;

pub type ModelSelection = (String, String, Arc<dyn SurfaceModelPort>, bool);

pub struct InitialModelSelection {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub port: Arc<dyn SurfaceModelPort>,
    pub enable_llm_intel: bool,
}

pub const PRIORITY_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "deepseek",
    "google",
    "openrouter",
    "moonshotai",
    "zhipuai",
    "alibaba",
    "minimax",
    "groq",
    "xai",
    "mistral",
    "togetherai",
    "fireworks-ai",
    "siliconflow",
    "cerebras",
    "deepinfra",
    "perplexity",
    "cohere",
    "volcengine",
];

/// Return whether outbound LLM provider / embedding HTTP adapters may connect to loopback
/// endpoints (`127.0.0.1`, `::1`, `localhost`) for local Ollama/vLLM/LM Studio inference.
///
/// Strictly `true` ONLY for `desktop` and `headless` profiles; fail-closed `false` for
/// `cloud`, `acp`, and any unrecognized profile.
pub fn llm_allow_loopback_for_profile(profile: &str) -> bool {
    matches!(
        profile.trim().to_ascii_lowercase().as_str(),
        "desktop" | "headless"
    )
}

pub fn vault_key_for_provider(provider_id: &str) -> String {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    format!("provider:{canonical}:api_key")
}

/// Resolve a provider's API key from encrypted `ApplicationCredentialVault` first,
/// falling back to any environment variable declared in the provider's `models.dev` `env` list.
/// Returns `(api_key, key_source, matched_env_var)` where `key_source` is `"vault"` or `"env"`.
pub fn resolve_provider_api_key(
    provider_id: &str,
    catalog: &ModelsDevCatalog,
    vault: Option<&ApplicationCredentialVault>,
) -> Option<(String, &'static str, Option<String>)> {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    if let Some(v) = vault {
        if let Ok(Some(key)) = v.get(&format!("provider:{canonical}:api_key")) {
            if !key.trim().is_empty() {
                return Some((key, "vault", None));
            }
        }
        // Backwards compatibility with pre-models.dev `provider:gemini:api_key` vault entries.
        if canonical == "google" {
            if let Ok(Some(key)) = v.get("provider:gemini:api_key") {
                if !key.trim().is_empty() {
                    return Some((key, "vault", None));
                }
            }
        }
        if canonical == "openai_responses" {
            if let Ok(Some(key)) = v.get("provider:openai:api_key") {
                if !key.trim().is_empty() {
                    return Some((key, "vault", None));
                }
            }
        }
    }

    if let Some(prov) = catalog.provider(&canonical) {
        if let Some((env_name, val)) = find_env_key_for_provider(prov) {
            return Some((val, "env", Some(env_name)));
        }
    }

    if canonical == "openai_responses" {
        if let Ok(val) = std::env::var("OPENAI_API_KEY") {
            if !val.trim().is_empty() {
                return Some((val, "env", Some("OPENAI_API_KEY".into())));
            }
        }
    }

    if canonical == "openai_compatible" {
        if let Ok(val) = std::env::var("OPENAI_COMPATIBLE_API_KEY") {
            if !val.trim().is_empty() {
                return Some((val, "env", Some("OPENAI_COMPATIBLE_API_KEY".into())));
            }
        }
    }

    None
}

/// List every runtime-supported `models.dev` provider that currently has a valid API key
/// in either `ApplicationCredentialVault` or process environment variables.
pub fn list_configured_providers(
    catalog: &ModelsDevCatalog,
    vault: Option<&ApplicationCredentialVault>,
) -> Vec<String> {
    let mut configured = Vec::new();
    for id in ordered_catalog_provider_ids(catalog) {
        if let Some(prov) = catalog.provider(&id) {
            if prov.is_runtime_supported()
                && resolve_provider_api_key(&prov.id, catalog, vault).is_some()
            {
                configured.push(prov.id.clone());
            }
        }
    }
    configured
}

pub fn ordered_catalog_provider_ids(catalog: &ModelsDevCatalog) -> Vec<String> {
    let mut out = Vec::with_capacity(catalog.providers.len());
    for &pid in PRIORITY_PROVIDERS {
        if catalog.providers.contains_key(pid) {
            out.push(pid.to_string());
        }
    }
    for pid in catalog.providers.keys() {
        if !PRIORITY_PROVIDERS.contains(&pid.as_str()) {
            out.push(pid.clone());
        }
    }
    out
}

pub fn resolve_initial_model_with_catalog(
    vault: Option<&ApplicationCredentialVault>,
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

    if let Some(provider) = explicit_provider.as_deref() {
        if let Ok((p, m, port, intel)) = build_model_from_settings_with_catalog(
            provider,
            explicit_model.as_deref().unwrap_or(""),
            explicit_base_url.as_deref(),
            None,
            ModelBuildContext {
                vault,
                image_resolver: image_resolver.clone(),
                audit_log: None,
                catalog,
                allow_loopback,
            },
        ) {
            let base_url = if matches!(p.as_str(), "local" | "auto") {
                String::new()
            } else {
                explicit_base_url.clone().unwrap_or_default()
            };
            return InitialModelSelection {
                provider: p,
                model: m,
                base_url,
                port,
                enable_llm_intel: intel,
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
        if let Some((key, _, _)) = resolve_provider_api_key(&prov.id, catalog, vault) {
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

#[derive(Clone, Copy)]
struct ProviderResolveFlags {
    allow_stored_key_on_custom_base: bool,
    allow_loopback: bool,
}

/// Resolve concrete `LlmProviderConfig` + metadata for any `models.dev` provider,
/// Ollama, or custom OpenAI-compatible gateway without mutating the vault.
///
/// Defense-in-depth: when a caller supplies a custom `base_url_override` that differs
/// from the provider's canonical default endpoint without explicitly supplying an
/// `api_key`, stored host vault/env secrets are NEVER auto-injected onto the custom URL.
pub fn resolve_provider_config_for_probe(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    vault: Option<&ApplicationCredentialVault>,
    catalog: &ModelsDevCatalog,
    allow_loopback: bool,
) -> Result<(LlmProviderConfig, String, String, Option<ModelsDevModel>), String> {
    resolve_provider_config_inner(
        provider,
        model_override,
        base_url_override,
        supplied_api_key,
        vault,
        catalog,
        ProviderResolveFlags {
            allow_stored_key_on_custom_base: false,
            allow_loopback,
        },
    )
}

fn resolve_provider_config_inner(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    vault: Option<&ApplicationCredentialVault>,
    catalog: &ModelsDevCatalog,
    flags: ProviderResolveFlags,
) -> Result<(LlmProviderConfig, String, String, Option<ModelsDevModel>), String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let fresh_key = supplied_api_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]");
    let model_opt = (!model_override.trim().is_empty()).then_some(model_override.trim());
    let custom_base = base_url_override.map(str::trim).filter(|s| !s.is_empty());

    match provider_norm.as_str() {
        "ollama" => {
            let model = model_opt.unwrap_or("llama3.2").to_string();
            let cfg = LlmProviderConfig::ollama(base_url_override, &model)
                .with_allow_loopback(flags.allow_loopback);
            Ok((cfg, "ollama".into(), model, None))
        }
        "openai_compatible" => {
            let base = custom_base
                .ok_or_else(|| "openai_compatible provider requires base_url".to_string())?;
            let key = fresh_key
                .map(str::to_string)
                .or_else(|| {
                    flags
                        .allow_stored_key_on_custom_base
                        .then(|| {
                            resolve_provider_api_key("openai_compatible", catalog, vault)
                                .map(|(k, _, _)| k)
                        })
                        .flatten()
                })
                .unwrap_or_default();
            let model = model_opt.unwrap_or("default").to_string();
            let cfg = LlmProviderConfig::openai_compatible(base, key, &model)
                .with_allow_loopback(flags.allow_loopback);
            Ok((cfg, "openai_compatible".into(), model, None))
        }
        "openai_responses" | "openai-responses" => {
            const DEFAULT_BASE: &str = "https://api.openai.com/v1";
            let custom_base_differs = custom_base.is_some_and(|raw| {
                let norm = raw.trim().trim_end_matches('/');
                !norm.eq_ignore_ascii_case(DEFAULT_BASE)
                    && !norm.eq_ignore_ascii_case("https://api.openai.com/v1/responses")
            });
            let allow_stored = flags.allow_stored_key_on_custom_base || !custom_base_differs;
            let key = fresh_key
                .map(str::to_string)
                .or_else(|| {
                    allow_stored
                        .then(|| {
                            resolve_provider_api_key("openai_responses", catalog, vault)
                                .map(|(k, _, _)| k)
                        })
                        .flatten()
                })
                .unwrap_or_default();
            if !custom_base_differs && key.trim().is_empty() {
                return Err(
                    "missing API key for provider 'openai_responses' (expected OPENAI_API_KEY)"
                        .into(),
                );
            }
            let openai_prov = catalog.provider("openai");
            let model = model_opt
                .map(str::to_string)
                .or_else(|| openai_prov.and_then(|p| p.default_model_id()))
                .unwrap_or_else(|| "gpt-4.1".into());
            let model_meta = openai_prov.and_then(|p| p.models.get(&model).cloned());
            let effective_base = custom_base.unwrap_or(DEFAULT_BASE);
            let mut cfg = LlmProviderConfig::openai_responses(key, &model)
                .with_base_url(Some(effective_base))
                .with_allow_loopback(flags.allow_loopback);
            if let Some(out_lim) = model_meta
                .as_ref()
                .map(|m| m.output_limit())
                .filter(|&n| n > 0)
            {
                cfg.default_max_tokens = Some((out_lim.clamp(1024, 16_384)) as u32);
            }
            Ok((cfg, "openai_responses".into(), model, model_meta))
        }
        _ => {
            let prov = catalog
                .provider(&provider_norm)
                .ok_or_else(|| format!("unsupported provider '{provider_norm}'"))?;
            let custom_base_differs = match custom_base {
                Some(raw) => {
                    let model_id = model_opt
                        .map(str::to_string)
                        .or_else(|| prov.default_model_id());
                    let model_meta = model_id.as_deref().and_then(|id| prov.models.get(id));
                    match (
                        prov.resolve_endpoint(model_meta, None).ok(),
                        prov.resolve_endpoint(model_meta, Some(raw)).ok(),
                    ) {
                        (Some(canon), Some(ovr)) => {
                            !canon.base_url.eq_ignore_ascii_case(&ovr.base_url)
                        }
                        _ => true,
                    }
                }
                None => false,
            };
            let allow_stored = flags.allow_stored_key_on_custom_base || !custom_base_differs;
            let key = fresh_key
                .map(str::to_string)
                .or_else(|| {
                    allow_stored
                        .then(|| {
                            resolve_provider_api_key(&prov.id, catalog, vault).map(|(k, _, _)| k)
                        })
                        .flatten()
                })
                .unwrap_or_default();
            let resolved = prov.build_provider_config(key, model_opt, base_url_override)?;
            Ok((
                resolved.config.with_allow_loopback(flags.allow_loopback),
                resolved.provider_id,
                resolved.model_id,
                resolved.model_meta,
            ))
        }
    }
}

/// Runtime dependencies used when resolving and constructing a `SurfaceModelPort`.
pub struct ModelBuildContext<'a> {
    pub vault: Option<&'a ApplicationCredentialVault>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub audit_log: Option<AuditLogService>,
    pub catalog: &'a ModelsDevCatalog,
    pub allow_loopback: bool,
}

/// Build or hot-swap a concrete `SurfaceModelPort` from live UI settings backed by
/// the live/cached `models.dev` catalog (supporting any `models.dev` provider with
/// API-key-only setup, local Ollama, custom `openai_compatible`, AutoBroker, and local echo).
pub fn build_model_from_settings_with_catalog(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    ctx: ModelBuildContext<'_>,
) -> Result<ModelSelection, String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let fresh_key = supplied_api_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]");

    match provider_norm.as_str() {
        "local" => Ok((
            "local".into(),
            "echo".into(),
            Arc::new(LocalEchoModel),
            false,
        )),
        "auto" => build_auto_broker_with_catalog(
            ctx.vault,
            ctx.image_resolver,
            ctx.audit_log,
            ctx.catalog,
            ctx.allow_loopback,
        ),
        _ => {
            let (cfg, prov_id, model_id, _) = resolve_provider_config_inner(
                &provider_norm,
                model_override,
                base_url_override,
                fresh_key,
                ctx.vault,
                ctx.catalog,
                ProviderResolveFlags {
                    allow_stored_key_on_custom_base: true,
                    allow_loopback: ctx.allow_loopback,
                },
            )?;
            let port = build_surface_model_with_media(cfg, ctx.image_resolver)
                .map_err(|e| e.to_string())?;
            if let (Some(v), Some(key)) = (ctx.vault, fresh_key) {
                if !matches!(provider_norm.as_str(), "" | "local" | "ollama" | "auto") {
                    let _ = v.put(&vault_key_for_provider(&provider_norm), key);
                }
            }
            Ok((prov_id, model_id, port, true))
        }
    }
}

fn build_auto_broker_with_catalog(
    vault: Option<&ApplicationCredentialVault>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    audit_log: Option<AuditLogService>,
    catalog: &ModelsDevCatalog,
    allow_loopback: bool,
) -> Result<ModelSelection, String> {
    let mut targets = Vec::new();
    for pid in ordered_catalog_provider_ids(catalog) {
        let Some(prov) = catalog.provider(&pid) else {
            continue;
        };
        if !prov.is_runtime_supported() || prov.needs_base_url() {
            continue;
        }
        let Some((key, _, _)) = resolve_provider_api_key(&prov.id, catalog, vault) else {
            continue;
        };
        let Ok(resolved) = prov.build_provider_config(key, None, None) else {
            continue;
        };
        let supports_vision = resolved
            .model_meta
            .as_ref()
            .is_some_and(ModelsDevModel::supports_vision);
        let supports_tools = resolved
            .model_meta
            .as_ref()
            .map(|m| m.tool_call)
            .unwrap_or(true);
        let max_context_tokens = resolved
            .model_meta
            .as_ref()
            .map(ModelsDevModel::context_limit)
            .filter(|&c| c > 0)
            .unwrap_or(128_000);
        let description = resolved
            .model_meta
            .as_ref()
            .and_then(|m| m.description.clone())
            .unwrap_or_else(|| format!("{} {}", resolved.provider_name, resolved.model_name));

        let cfg = resolved.config.with_allow_loopback(allow_loopback);
        if let Ok(port) = build_surface_model_with_media(cfg, image_resolver.clone()) {
            targets.push(ModelTarget {
                meta: ModelTargetMeta {
                    id: format!("{}:{}", resolved.provider_id, resolved.model_id),
                    provider: resolved.provider_id,
                    model: resolved.model_id,
                    description,
                    supports_vision,
                    supports_tools,
                    max_context_tokens,
                },
                port,
            });
        }
    }
    if targets.is_empty() {
        return Err("auto broker requires at least one configured LLM provider key".into());
    }
    let default_id = targets[0].meta.id.clone();
    let router_port = Arc::clone(&targets[0].port);
    let router_header = EpochHeader {
        provider: targets[0].meta.provider.clone(),
        model: targets[0].meta.model.clone(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec!["route_request".into()],
    };
    let mut broker = AutoBroker::new(targets, default_id)
        .map_err(|e| e.to_string())?
        .with_router_agent(router_port, router_header);
    if let Some(audit) = audit_log {
        broker = broker.with_audit_hook(Arc::new(move |rec| {
            audit.record_routing(
                &rec.chosen_target_id,
                &rec.rationale,
                rec.delegated_to_router_agent,
                rec.latency_ms,
            );
        }));
    }
    Ok(("auto".into(), "auto-broker".into(), Arc::new(broker), true))
}

/// Construct the local-first `EmbeddingPort`: uses Ollama/OpenAI HTTP embeddings
/// when `AGISTACK_EMBED_URL` or `OLLAMA_EMBED_MODEL` is configured (falling back
/// seamlessly to `LocalHashEmbedder`), or pure offline `LocalHashEmbedder` by default.
pub fn build_local_embedder(allow_loopback: bool) -> Arc<dyn EmbeddingPort> {
    let local: Arc<dyn EmbeddingPort> = Arc::new(LocalHashEmbedder::default());
    if let Ok(model) = std::env::var("OLLAMA_EMBED_MODEL") {
        if !model.trim().is_empty() {
            let base = std::env::var("OLLAMA_BASE_URL").ok();
            if let Ok(client) = HttpEmbeddingClient::ollama(base.as_deref(), model) {
                return Arc::new(
                    client
                        .with_allow_loopback(allow_loopback)
                        .with_fallback(local),
                );
            }
        }
    }
    if let Ok(url) = std::env::var("AGISTACK_EMBED_URL") {
        if !url.trim().is_empty() {
            let key = std::env::var("AGISTACK_EMBED_API_KEY")
                .or_else(|_| std::env::var("OPENAI_API_KEY"))
                .unwrap_or_default();
            let model = std::env::var("AGISTACK_EMBED_MODEL")
                .unwrap_or_else(|_| "text-embedding-3-small".into());
            if let Ok(client) = HttpEmbeddingClient::openai_compatible(url, key, model) {
                return Arc::new(
                    client
                        .with_allow_loopback(allow_loopback)
                        .with_fallback(local),
                );
            }
        }
    }
    local
}
