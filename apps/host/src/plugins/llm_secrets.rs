//! ScopedHostApi secret-port backed provider key resolution & model construction
//! for `agistack.llm-router` (zero direct `ApplicationCredentialVault` backdoor).

use std::fmt::Write as _;
use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::EpochHeader;
use agistack_llm::{
    build_surface_model_with_media, find_env_key_for_provider, AutoBroker, ImageBlobResolver,
    LlmProviderConfig, ModelTarget, ModelTargetMeta, ModelsDevCatalog, ModelsDevModel,
};
use agistack_runtime::ScopedHostApi;
use agistack_vault_auth::ApplicationCredentialVault;

use crate::mock_model::LocalEchoModel;
use crate::plugins::llm_and_tools::LLM_PLUGIN_ID;
use crate::wiring::{ordered_catalog_provider_ids, ModelSelection};

pub const LLM_SECRET_TENANT: &str = "default";

/// Colon-free, slash-free, dotdot-free scoped vault key for a canonical LLM provider.
///
/// Standard canonical IDs (`[a-zA-Z0-9_-]`) stay clean (`provider.<canonical>.api_key`).
/// Any other byte (including `~`, `:`, `/`, `.`, whitespace, control chars, or non-ASCII)
/// is injectively encoded as `~{:02x}` so distinct provider IDs can never collide and
/// `ApplicationCredentialVault::build_scoped_key` validation always accepts the key.
pub fn provider_secret_key(provider_id: &str) -> String {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    if canonical.is_empty() {
        return "provider.~empty.api_key".to_string();
    }
    let mut encoded = String::with_capacity(canonical.len());
    for byte in canonical.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "~{byte:02x}");
        }
    }
    format!("provider.{encoded}.api_key")
}

/// Idempotent, crash-safe Host boot migration moving legacy unscoped `provider:<id>:api_key`
/// records into `agistack.llm-router`'s isolated `(default, agistack.llm-router, provider.<sanitized_canonical>.api_key)`
/// namespace.
///
/// Canonical legacy keys (`google`, `openai_responses`) are processed before alias keys
/// (`gemini`, `openai-responses`). Each legacy key is deleted ONLY after confirming the
/// scoped key is already present or `put_scoped` succeeded, preventing deleted/rotated keys
/// from resurrecting on subsequent restarts.
pub fn migrate_legacy_provider_keys_to_plugin_secrets(vault: Option<&ApplicationCredentialVault>) {
    let Some(vault) = vault else {
        return;
    };
    let Ok(keys) = vault.list_record_keys_with_prefix("provider:") else {
        return;
    };
    let mut entries: Vec<(bool, String, String)> = keys
        .into_iter()
        .filter_map(|legacy_key| {
            let rest = legacy_key.strip_prefix("provider:")?;
            let raw_provider = rest.strip_suffix(":api_key")?;
            let canonical = ModelsDevCatalog::canonical_provider_id(raw_provider);
            let is_alias = raw_provider != canonical;
            Some((is_alias, legacy_key, canonical))
        })
        .collect();
    // Sort canonical keys (is_alias = false) strictly before aliases (is_alias = true).
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, legacy_key, canonical) in entries {
        let scoped_key = provider_secret_key(&canonical);
        match vault.get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &scoped_key) {
            Ok(Some(_)) => {
                if let Err(err) = vault.clear(&legacy_key) {
                    tracing::warn!(
                        provider = %canonical,
                        error = %err,
                        "failed to remove already-migrated legacy provider API key"
                    );
                }
            }
            Ok(None) => match vault.get(&legacy_key) {
                Ok(Some(plaintext)) if !plaintext.trim().is_empty() => {
                    match vault.put_scoped(
                        LLM_SECRET_TENANT,
                        LLM_PLUGIN_ID,
                        &scoped_key,
                        &plaintext,
                    ) {
                        Ok(()) => {
                            if let Err(err) = vault.clear(&legacy_key) {
                                tracing::warn!(
                                    provider = %canonical,
                                    error = %err,
                                    "migrated provider API key but failed to clear legacy record"
                                );
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                provider = %canonical,
                                error = %err,
                                "failed to migrate legacy provider API key into llm-router scoped vault"
                            );
                        }
                    }
                }
                Ok(Some(_)) => {
                    if let Err(err) = vault.clear(&legacy_key) {
                        tracing::warn!(
                            provider = %canonical,
                            error = %err,
                            "failed to clear empty legacy provider API key"
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        provider = %canonical,
                        error = %err,
                        "failed to read legacy provider API key during migration"
                    );
                }
            },
            Err(err) => {
                tracing::warn!(
                    provider = %canonical,
                    error = %err,
                    "failed to inspect scoped provider API key during migration"
                );
            }
        }
    }
}

/// Resolve a provider API key via `ScopedHostApi::secret_get` first, falling back to env vars.
pub async fn resolve_provider_api_key_via_host(
    host: &ScopedHostApi,
    provider_id: &str,
    catalog: &ModelsDevCatalog,
) -> Option<(String, &'static str, Option<String>)> {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    if let Ok(Some(key)) = host
        .secret_get(LLM_SECRET_TENANT, &provider_secret_key(&canonical))
        .await
    {
        if !key.trim().is_empty() {
            return Some((key, "vault", None));
        }
    }
    if canonical == "google" {
        if let Ok(Some(key)) = host
            .secret_get(LLM_SECRET_TENANT, "provider.gemini.api_key")
            .await
        {
            if !key.trim().is_empty() {
                return Some((key, "vault", None));
            }
        }
    }
    if canonical == "openai_responses" {
        if let Ok(Some(key)) = host
            .secret_get(LLM_SECRET_TENANT, "provider.openai.api_key")
            .await
        {
            if !key.trim().is_empty() {
                return Some((key, "vault", None));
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

pub async fn list_configured_providers_via_host(
    host: &ScopedHostApi,
    catalog: &ModelsDevCatalog,
) -> Vec<String> {
    let mut configured = Vec::new();
    for id in ordered_catalog_provider_ids(catalog) {
        if let Some(prov) = catalog.provider(&id) {
            if prov.is_runtime_supported()
                && resolve_provider_api_key_via_host(host, &prov.id, catalog)
                    .await
                    .is_some()
            {
                configured.push(prov.id.clone());
            }
        }
    }
    configured
}

pub struct HostModelBuildContext<'a> {
    pub host: &'a ScopedHostApi,
    pub network: &'a agistack_llm::NetworkPolicy,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub catalog: &'a ModelsDevCatalog,
    pub allow_loopback: bool,
}

#[derive(Clone, Copy)]
struct ResolveFlags {
    allow_stored_key_on_custom_base: bool,
    allow_loopback: bool,
}

pub async fn resolve_provider_config_for_probe_via_host(
    host: &ScopedHostApi,
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    catalog: &ModelsDevCatalog,
    allow_loopback: bool,
) -> Result<(LlmProviderConfig, String, String, Option<ModelsDevModel>), String> {
    resolve_provider_config_via_host_inner(
        host,
        provider,
        model_override,
        base_url_override,
        supplied_api_key,
        catalog,
        ResolveFlags {
            allow_stored_key_on_custom_base: false,
            allow_loopback,
        },
    )
    .await
}

/// For an endpoint resolved by the server from an existing binding only.
/// Untrusted /test overrides must continue to use the separate probe resolver.
pub(super) async fn saved_provider_config(
    host: &ScopedHostApi,
    catalog: &ModelsDevCatalog,
    provider: &str,
    model: &str,
    base: Option<&str>,
    allow_loopback: bool,
) -> Result<LlmProviderConfig, String> {
    resolve_provider_config_via_host_inner(
        host,
        provider,
        model,
        base,
        None,
        catalog,
        ResolveFlags {
            allow_stored_key_on_custom_base: true,
            allow_loopback,
        },
    )
    .await
    .map(|tuple| tuple.0)
}

/// The effective URL belongs to the constructed client. A refreshed catalog
/// must not silently change the address shown as active in diagnostics.
pub(super) struct RouterModel {
    pub selection: ModelSelection,
    pub endpoint: String,
}

pub(super) async fn build_model_from_settings_via_host(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    ctx: HostModelBuildContext<'_>,
) -> Result<RouterModel, String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let fresh_key = supplied_api_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]");

    match provider_norm.as_str() {
        "local" => Ok(RouterModel {
            selection: (
                "local".into(),
                "echo".into(),
                Arc::new(LocalEchoModel),
                false,
            ),
            endpoint: String::new(),
        }),
        "auto" => build_auto_broker_via_host(
            ctx.host,
            ctx.image_resolver,
            ctx.catalog,
            ctx.allow_loopback,
            ctx.network,
        )
        .await
        .map(|selection| RouterModel {
            selection,
            endpoint: String::new(),
        }),
        _ => {
            let (cfg, prov_id, model_id, _) = resolve_provider_config_via_host_inner(
                ctx.host,
                &provider_norm,
                model_override,
                base_url_override,
                fresh_key,
                ctx.catalog,
                ResolveFlags {
                    allow_stored_key_on_custom_base: true,
                    allow_loopback: ctx.allow_loopback,
                },
            )
            .await?;
            let endpoint = cfg.base_url.clone();
            let cfg = cfg.with_network_policy(&prov_id, ctx.network);
            let port = build_surface_model_with_media(cfg, ctx.image_resolver)
                .map_err(|e| e.to_string())?;
            Ok(RouterModel {
                selection: (prov_id, model_id, port, true),
                endpoint,
            })
        }
    }
}

async fn resolve_provider_config_via_host_inner(
    host: &ScopedHostApi,
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    catalog: &ModelsDevCatalog,
    flags: ResolveFlags,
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
            let key = if let Some(k) = fresh_key {
                k.to_string()
            } else if flags.allow_stored_key_on_custom_base {
                resolve_provider_api_key_via_host(host, "openai_compatible", catalog)
                    .await
                    .map(|(k, _, _)| k)
                    .unwrap_or_default()
            } else {
                String::new()
            };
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
            let key = if let Some(k) = fresh_key {
                k.to_string()
            } else if allow_stored {
                resolve_provider_api_key_via_host(host, "openai_responses", catalog)
                    .await
                    .map(|(k, _, _)| k)
                    .unwrap_or_default()
            } else {
                String::new()
            };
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
            let key = if let Some(k) = fresh_key {
                k.to_string()
            } else if allow_stored {
                resolve_provider_api_key_via_host(host, &prov.id, catalog)
                    .await
                    .map(|(k, _, _)| k)
                    .unwrap_or_default()
            } else {
                String::new()
            };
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

async fn build_auto_broker_via_host(
    host: &ScopedHostApi,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    catalog: &ModelsDevCatalog,
    allow_loopback: bool,
    network: &agistack_llm::NetworkPolicy,
) -> Result<ModelSelection, String> {
    let mut targets = Vec::new();
    for pid in ordered_catalog_provider_ids(catalog) {
        let Some(prov) = catalog.provider(&pid) else {
            continue;
        };
        if !prov.is_runtime_supported() || prov.needs_base_url() {
            continue;
        }
        let Some((key, _, _)) = resolve_provider_api_key_via_host(host, &prov.id, catalog).await
        else {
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
        let cfg = resolved
            .config
            .with_allow_loopback(allow_loopback)
            .with_network_policy(&resolved.provider_id, network);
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
    let router_port: Arc<dyn SurfaceModelPort> = Arc::clone(&targets[0].port);
    let router_header = EpochHeader {
        provider: targets[0].meta.provider.clone(),
        model: targets[0].meta.model.clone(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec!["route_request".into()],
    };
    let broker = AutoBroker::new(targets, default_id)
        .map_err(|e| e.to_string())?
        .with_router_agent(router_port, router_header);
    Ok(("auto".into(), "auto-broker".into(), Arc::new(broker), true))
}
