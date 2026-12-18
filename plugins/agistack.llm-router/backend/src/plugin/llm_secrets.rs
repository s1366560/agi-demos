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
use agistack_plugin_sdk::native::{RuntimeResult, ScopedHostApi};

use crate::plugin::{ordered_catalog_provider_ids, ModelSelection};
use agistack_llm::echo::LocalEchoModel;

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

/// Read access to the router's scoped provider keys. During activation this is
/// the current plugin capability. Before the kernel boots it is a read-only
/// adapter pinned to the same plugin and tenant.
#[async_trait::async_trait]
pub trait ProviderKeys: Send + Sync {
    async fn provider_key(&self, key: &str) -> Option<String>;
    fn bind_policy(&self, cfg: LlmProviderConfig) -> LlmProviderConfig {
        cfg
    }
}

// A native bootstrap may construct a port before a package exists. Once a
// signed policy is installed, every provider and AutoBroker target uses it.
struct BoundPolicy(ScopedHostApi);

impl std::fmt::Debug for BoundPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoundPolicy")
    }
}

#[async_trait::async_trait]
impl agistack_llm::policy::ModelPolicy for BoundPolicy {
    async fn apply(
        &self,
        operation: &str,
        input: serde_json::Value,
    ) -> agistack_core::ports::CoreResult<serde_json::Value> {
        let caller = agistack_plugin_sdk::native::PrincipalContext::system();
        let denied = || {
            agistack_core::ports::CoreError::Llm(
                "MODEL_POLICY_UNAVAILABLE: model policy rejected the operation".into(),
            )
        };
        self.0
            .require_execution_capability("llm:use")
            .map_err(|_| denied())?;
        let response = self
            .0
            .stream_policy(&caller, operation, input)
            .await
            .map_err(|_| denied())?;
        self.0
            .require_execution_capability("llm:use")
            .map_err(|_| denied())?;
        Ok(response)
    }
}

#[async_trait::async_trait]
impl ProviderKeys for ScopedHostApi {
    fn bind_policy(&self, cfg: LlmProviderConfig) -> LlmProviderConfig {
        if self.has_stream_policy() {
            cfg.with_policy(Arc::new(BoundPolicy(self.clone())))
        } else {
            cfg
        }
    }
    async fn provider_key(&self, key: &str) -> Option<String> {
        self.secret_get(LLM_SECRET_TENANT, key).await.ok().flatten()
    }
}

pub async fn resolve_provider_api_key_via_host(
    host: &dyn ProviderKeys,
    provider_id: &str,
    catalog: &ModelsDevCatalog,
) -> Option<(String, &'static str, Option<String>)> {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    let primary = provider_secret_key(&canonical);
    let alias = match canonical.as_str() {
        "google" => Some("provider.gemini.api_key"),
        "openai_responses" => Some("provider.openai.api_key"),
        _ => None,
    };
    for name in std::iter::once(primary.as_str()).chain(alias) {
        if let Some(key) = host
            .provider_key(name)
            .await
            .filter(|s| !s.trim().is_empty())
        {
            return Some((key, "vault", None));
        }
    }

    let key = provider_env_key(&canonical, catalog)?;
    // An environment variable explicitly paired with a gateway must not
    // also be forwarded to a catalog endpoint (including provider aliases).
    if let Some(target) = EndpointKey::from_environment(catalog) {
        if provider_env_key(&target.provider, catalog).is_some_and(|other| other.2 == key.2) {
            return None;
        }
    }
    Some(key)
}

fn provider_env_key(
    canonical: &str,
    catalog: &ModelsDevCatalog,
) -> Option<(String, &'static str, Option<String>)> {
    if let Some(prov) = catalog.provider(canonical) {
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

/// A custom address and its credential share one encrypted vault record, so
/// neither a concurrent edit nor a restart can pair an old key with a new URL.
/// The ordinary provider slot and its aliases remain for catalog endpoints.
#[derive(PartialEq, Eq)]
pub(super) struct EndpointKey {
    provider: String,
    custom: Option<String>,
}

fn custom_secret_key(provider: &str) -> String {
    format!("{}.endpoint", provider_secret_key(provider))
}

/// Only report slots that DELETE for this provider actually removes. For
/// example, Responses can borrow OpenAI's key, but cannot delete that key.
pub(super) fn provider_secret_slots(canonical: &str) -> impl Iterator<Item = String> {
    [provider_secret_key(canonical), custom_secret_key(canonical)]
        .into_iter()
        .chain((canonical == "google").then(|| "provider.gemini.api_key".to_owned()))
}

pub(super) async fn list_vault_providers(
    host: &dyn ProviderKeys,
    catalog: &ModelsDevCatalog,
) -> Vec<String> {
    let mut ids = ordered_catalog_provider_ids(catalog);
    for extra in ["openai_compatible", "openai_responses"] {
        if !catalog.providers.contains_key(extra) {
            ids.push(extra.to_owned());
        }
    }
    let mut saved = Vec::new();
    for id in ids {
        for slot in provider_secret_slots(&id) {
            if host.provider_key(&slot).await.is_some() {
                saved.push(id);
                break;
            }
        }
    }
    saved
}

impl EndpointKey {
    pub(super) fn for_model(
        catalog: &ModelsDevCatalog,
        provider: &str,
        model: &str,
        base: Option<&str>,
    ) -> Self {
        let provider = ModelsDevCatalog::canonical_provider_id(provider);
        let custom = base
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| {
                let raw = raw.trim_end_matches('/');
                match provider.as_str() {
                    "openai_compatible" => Some(raw.to_owned()),
                    "openai_responses" => (!matches!(
                        raw,
                        "https://api.openai.com/v1" | "https://api.openai.com/v1/responses"
                    ))
                    .then(|| raw.to_owned()),
                    _ => {
                        let Some(prov) = catalog.provider(&provider) else {
                            return Some(raw.to_owned());
                        };
                        let id = if model.trim().is_empty() {
                            prov.default_model_id()
                        } else {
                            Some(model.trim().to_owned())
                        };
                        let meta = id.as_deref().and_then(|id| prov.models.get(id));
                        let resolved = prov
                            .resolve_endpoint(meta, Some(raw))
                            .map(|ep| ep.base_url)
                            .unwrap_or_else(|_| raw.to_owned());
                        (!prov
                            .resolve_endpoint(meta, None)
                            .is_ok_and(|ep| ep.base_url == resolved))
                        .then_some(resolved)
                    }
                }
            });
        Self { provider, custom }
    }

    fn from_environment(catalog: &ModelsDevCatalog) -> Option<Self> {
        let provider = std::env::var("LLM_PROVIDER").ok()?;
        let base = std::env::var("LLM_BASE_URL").ok()?;
        let model = std::env::var("LLM_MODEL").unwrap_or_default();
        let target = Self::for_model(catalog, &provider, &model, Some(&base));
        target.custom.is_some().then_some(target)
    }

    pub(super) async fn resolve(
        &self,
        host: &dyn ProviderKeys,
        catalog: &ModelsDevCatalog,
    ) -> Option<(String, &'static str, Option<String>)> {
        let Some(endpoint) = &self.custom else {
            return resolve_provider_api_key_via_host(host, &self.provider, catalog).await;
        };
        if let Some(record) = host.provider_key(&custom_secret_key(&self.provider)).await {
            let (saved, key): (String, String) = serde_json::from_str(&record).ok()?;
            if saved == *endpoint && !key.trim().is_empty() {
                return Some((key, "vault", None));
            }
        }
        if Self::from_environment(catalog).as_ref() == Some(self) {
            return provider_env_key(&self.provider, catalog);
        }
        None
    }

    pub(super) fn slot(&self) -> String {
        if self.custom.is_some() {
            custom_secret_key(&self.provider)
        } else {
            provider_secret_key(&self.provider)
        }
    }

    pub(super) async fn save(&self, host: &ScopedHostApi, key: &str) -> RuntimeResult<()> {
        if let Some(endpoint) = &self.custom {
            let value = serde_json::json!([endpoint, key]).to_string();
            host.secret_set(
                LLM_SECRET_TENANT,
                &custom_secret_key(&self.provider),
                &value,
            )
            .await
        } else {
            host.secret_set(LLM_SECRET_TENANT, &provider_secret_key(&self.provider), key)
                .await
        }
    }
}

pub async fn list_configured_providers_via_host(
    host: &dyn ProviderKeys,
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
    pub host: &'a dyn ProviderKeys,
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
    host: &dyn ProviderKeys,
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

/// The effective URL belongs to the constructed client. A refreshed catalog
/// must not silently change the address shown as active in diagnostics.
pub struct RouterModel {
    pub selection: ModelSelection,
    pub endpoint: String,
}

pub async fn build_model_from_settings_via_host(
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
            let port =
                build_surface_model_with_media(ctx.host.bind_policy(cfg), ctx.image_resolver)
                    .map_err(|e| e.to_string())?;
            Ok(RouterModel {
                selection: (prov_id, model_id, port, true),
                endpoint,
            })
        }
    }
}

async fn resolve_provider_config_via_host_inner(
    host: &dyn ProviderKeys,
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

    if provider_norm == "ollama" {
        let model = model_opt.unwrap_or("llama3.2").to_string();
        let cfg = LlmProviderConfig::ollama(base_url_override, &model)
            .with_allow_loopback(flags.allow_loopback);
        return Ok((cfg, "ollama".into(), model, None));
    }
    let target = EndpointKey::for_model(catalog, &provider_norm, model_override, custom_base);
    let key = if let Some(k) = fresh_key {
        k.to_string()
    } else if flags.allow_stored_key_on_custom_base || target.custom.is_none() {
        target
            .resolve(host, catalog)
            .await
            .map(|(k, _, _)| k)
            .unwrap_or_default()
    } else {
        String::new()
    };

    match provider_norm.as_str() {
        "openai_compatible" => {
            let base = custom_base
                .ok_or_else(|| "openai_compatible provider requires base_url".to_string())?;
            let model = model_opt.unwrap_or("default").to_string();
            let cfg = LlmProviderConfig::openai_compatible(base, key, &model)
                .with_allow_loopback(flags.allow_loopback);
            Ok((cfg, "openai_compatible".into(), model, None))
        }
        "openai_responses" | "openai-responses" => {
            const DEFAULT_BASE: &str = "https://api.openai.com/v1";
            if target.custom.is_none() && key.trim().is_empty() {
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
    host: &dyn ProviderKeys,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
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
        let cfg = resolved.config.with_allow_loopback(allow_loopback);
        if let Ok(port) =
            build_surface_model_with_media(host.bind_policy(cfg), image_resolver.clone())
        {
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
