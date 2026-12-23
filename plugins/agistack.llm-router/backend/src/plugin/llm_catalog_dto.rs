//! DTO builders and shared route dependencies for `agistack.llm-router`
//! using `ScopedHostApi` secret storage (zero direct vault or `SharedModelSlot` handles).

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use agistack_llm::{
    ImageBlobResolver, ModelsDevCatalog, ModelsDevModel, ModelsDevProvider, ModelsDevRegistry,
    ModelsDevSyncStatus,
};
use agistack_llm_router_contracts::{
    LlmRouterStatusDto, ModelsDevCatalogStatusDto, ModelsDevModelDto, ModelsDevProviderSummaryDto,
};
use agistack_plugin_sdk::native::ScopedHostApi;

use crate::plugin::llm_secrets::{
    list_configured_providers_via_host, list_vault_providers, EndpointKey,
};
use crate::plugin::realtime::RealtimeSlotState;

pub const ACTIVE_BINDING_STORAGE_KEY: &str = "active_binding";

#[derive(Clone)]
pub struct LlmRouteDeps {
    /// Local display metadata `(provider, model, llm_intelligence)` owned by `llm-router`.
    pub active_meta: Arc<RwLock<(String, String, bool)>>,
    pub(super) bound_endpoint: Arc<RwLock<String>>,
    pub active_base_url: Arc<RwLock<String>>,
    /// Independent optional Realtime multimodal model slot state.
    pub realtime_state: Arc<RwLock<RealtimeSlotState>>,
    /// Monotonic generation counter invalidated on every realtime bind, unbind, and dispose
    /// so previously cloned `BoundRealtimeBrokerHandle` instances fail closed immediately.
    pub realtime_gen: Arc<AtomicU64>,
    /// Monotonic generation counter shared between `on_settings_change`, `POST /configure`,
    /// and `on_dispose_sync` so slower earlier rebinds never overwrite newer active state.
    pub rebind_gen: Arc<AtomicU64>,
    pub committed_gen: Arc<AtomicU64>,
    /// Short-lived synchronous lock serializing `model_bind` + metadata commit (NEVER held across `.await`).
    pub rebind_commit_lock: Arc<Mutex<()>>,
    pub(super) write_gate: Arc<tokio::sync::Mutex<()>>,
    pub registry: Arc<ModelsDevRegistry>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub allow_loopback: bool,
}

impl LlmRouteDeps {
    // Snapshot the address and provider from one completed binding.
    pub(super) fn active_selection(&self) -> (String, String, bool, String) {
        let _guard = self
            .rebind_commit_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (provider, model, intel) = self
            .active_meta
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let base_url = self
            .active_base_url
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        (provider, model, intel, base_url)
    }
}

pub fn sync_status_dto(status: ModelsDevSyncStatus) -> ModelsDevCatalogStatusDto {
    ModelsDevCatalogStatusDto {
        source: status.source,
        base_url: status.base_url,
        synced_at_ms: status.synced_at_ms,
        provider_count: status.provider_count,
        model_count: status.model_count,
        canonical_model_count: status.canonical_model_count,
        last_error: status.last_error,
    }
}

pub async fn build_provider_summary_via_host(
    provider: &ModelsDevProvider,
    base_url: &str,
    active_provider: &str,
    active_model: &str,
    active_base_url: &str,
    catalog: &ModelsDevCatalog,
    host: &ScopedHostApi,
) -> ModelsDevProviderSummaryDto {
    let endpoint = provider.resolve_endpoint(None, None);
    let (protocol, supported, needs_api_key, needs_base_url, resolved_api) = match endpoint {
        Ok(ep) => (
            ep.protocol_label.to_string(),
            true,
            ep.needs_api_key,
            !ep.unresolved_placeholders.is_empty(),
            Some(ep.base_url),
        ),
        Err(_) => (
            "unsupported".to_string(),
            false,
            true,
            true,
            provider.api.clone(),
        ),
    };

    let active = ModelsDevCatalog::canonical_provider_id(active_provider) == provider.id;
    let target = EndpointKey::for_model(
        catalog,
        &provider.id,
        active_model,
        active.then_some(active_base_url),
    );
    let (configured, key_source, env_var_matched) = match target.resolve(host, catalog).await {
        Some((_, src, env_var)) => (true, src.to_string(), env_var),
        None => (!needs_api_key, "none".to_string(), None),
    };

    ModelsDevProviderSummaryDto {
        id: provider.id.clone(),
        name: provider.display_name().to_string(),
        logo_url: ModelsDevCatalog::logo_url(base_url, &provider.id),
        doc: provider.doc.clone(),
        api: resolved_api,
        npm: provider.npm.clone(),
        env: provider.env.clone(),
        protocol,
        supported,
        needs_api_key,
        needs_base_url,
        model_count: provider.models.len(),
        default_model_id: provider.default_model_id(),
        configured,
        key_source,
        env_var_matched,
        active,
    }
}

pub fn model_sort_key(m: &ModelsDevModel) -> (u8, u8, u8, &str, u64) {
    (
        u8::from(m.is_chat_eligible()),
        u8::from(m.tool_call),
        u8::from(m.status.is_none()),
        m.last_updated
            .as_deref()
            .or(m.release_date.as_deref())
            .unwrap_or(""),
        m.context_limit(),
    )
}

pub fn build_model_dto(
    provider_id: &str,
    model: &ModelsDevModel,
    base_url: &str,
) -> ModelsDevModelDto {
    let lab = model.lab();
    let lab_logo_url = lab
        .as_deref()
        .map(|l| ModelsDevCatalog::lab_logo_url(base_url, l));
    ModelsDevModelDto {
        id: model.id.clone(),
        provider_id: provider_id.to_string(),
        name: model.display_name().to_string(),
        description: model.description.clone(),
        family: model.family.clone(),
        canonical_model_id: model.canonical_model_id.clone(),
        lab,
        lab_logo_url,
        model_type: model.model_type.clone(),
        status: model.status.clone(),
        attachment: model.attachment,
        reasoning: model.reasoning,
        tool_call: model.tool_call,
        structured_output: model.structured_output,
        temperature: model.temperature,
        open_weights: model.open_weights,
        knowledge: model.knowledge.clone(),
        release_date: model.release_date.clone(),
        last_updated: model.last_updated.clone(),
        context_limit: model.context_limit(),
        input_limit: model.limit.as_ref().and_then(|l| l.input),
        output_limit: model.output_limit(),
        input_modalities: model
            .modalities
            .as_ref()
            .map(|m| m.input.clone())
            .unwrap_or_default(),
        output_modalities: model
            .modalities
            .as_ref()
            .map(|m| m.output.clone())
            .unwrap_or_default(),
        cost_input: model.cost.as_ref().and_then(|c| c.input),
        cost_output: model.cost.as_ref().and_then(|c| c.output),
        cost_cache_read: model.cost.as_ref().and_then(|c| c.cache_read),
        cost_cache_write: model.cost.as_ref().and_then(|c| c.cache_write),
        cost_reasoning: model.cost.as_ref().and_then(|c| c.reasoning),
    }
}

pub async fn build_status_dto_via_host(
    deps: &LlmRouteDeps,
    host: &ScopedHostApi,
    can_configure: bool,
) -> LlmRouterStatusDto {
    let (provider, model, intel, base_url) = deps.active_selection();
    let catalog = deps.registry.snapshot();
    let sync = deps.registry.status();
    let mut configured_providers = list_configured_providers_via_host(host, &catalog).await;
    if !base_url.is_empty()
        && !configured_providers.contains(&provider)
        && EndpointKey::for_model(&catalog, &provider, &model, Some(&base_url))
            .resolve(host, &catalog)
            .await
            .is_some()
    {
        configured_providers.push(provider.clone());
    }

    let is_responses = provider == "openai_responses";
    let catalog_provider = catalog.provider(if is_responses {
        "openai"
    } else {
        provider.as_str()
    });
    let catalog_model = catalog_provider.and_then(|p| p.models.get(&model));
    let provider_name = if is_responses {
        "OpenAI Responses".to_string()
    } else {
        catalog_provider
            .map(|p| p.display_name().to_string())
            .unwrap_or_else(|| provider.clone())
    };
    let logo_url = catalog_provider.map(|p| ModelsDevCatalog::logo_url(&sync.base_url, &p.id));
    let model_name = catalog_model
        .map(|m| m.display_name().to_string())
        .unwrap_or_else(|| model.clone());
    let resolved_base = if !base_url.trim().is_empty() {
        base_url
    } else if is_responses {
        "https://api.openai.com/v1".to_string()
    } else {
        catalog_provider
            .and_then(|p| p.resolve_endpoint(catalog_model, None).ok())
            .map(|ep| ep.base_url)
            .unwrap_or_default()
    };

    LlmRouterStatusDto {
        can_configure: Some(can_configure),
        provider,
        provider_name,
        logo_url,
        model,
        model_name,
        base_url: resolved_base,
        llm_intelligence: intel,
        context_limit: catalog_model
            .map(ModelsDevModel::context_limit)
            .unwrap_or(0),
        output_limit: catalog_model.map(ModelsDevModel::output_limit).unwrap_or(0),
        supports_vision: catalog_model
            .map(ModelsDevModel::supports_vision)
            .unwrap_or(false),
        supports_tools: catalog_model.map(|m| m.tool_call).unwrap_or(intel),
        supports_reasoning: catalog_model.map(|m| m.reasoning).unwrap_or(false),
        configured_providers,
        vault_providers: if can_configure {
            Some(list_vault_providers(host, &catalog).await)
        } else {
            None
        },
        catalog_source: sync.source,
        catalog_synced_at_ms: sync.synced_at_ms,
    }
}
