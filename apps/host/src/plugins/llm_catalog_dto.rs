//! DTO builders and shared route dependencies for `agistack.llm-router`.

use std::sync::{Arc, RwLock};

use agistack_api::contracts_llm::{
    LlmRouterStatusDto, ModelsDevCatalogStatusDto, ModelsDevModelDto, ModelsDevProviderSummaryDto,
};
use agistack_llm::{
    ImageBlobResolver, ModelsDevCatalog, ModelsDevModel, ModelsDevProvider, ModelsDevRegistry,
    ModelsDevSyncStatus,
};
use agistack_vault_auth::ApplicationCredentialVault;

use crate::plugins::llm_and_tools::SharedModelSlot;
use crate::wiring::{list_configured_providers, resolve_provider_api_key};

pub const ACTIVE_BINDING_STORAGE_KEY: &str = "active_binding";

#[derive(Clone)]
pub struct LlmRouteDeps {
    pub slot: SharedModelSlot,
    pub active_base_url: Arc<RwLock<String>>,
    pub registry: Arc<ModelsDevRegistry>,
    pub vault: Option<Arc<ApplicationCredentialVault>>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub allow_loopback: bool,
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

pub fn build_provider_summary(
    provider: &ModelsDevProvider,
    base_url: &str,
    active_provider: &str,
    catalog: &ModelsDevCatalog,
    vault: Option<&ApplicationCredentialVault>,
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

    let (configured, key_source, env_var_matched) =
        match resolve_provider_api_key(&provider.id, catalog, vault) {
            Some((_, src, env_var)) => (true, src.to_string(), env_var),
            None => (!needs_api_key, "none".to_string(), None),
        };

    let active_canonical = ModelsDevCatalog::canonical_provider_id(active_provider);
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
        active: active_canonical == provider.id,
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

pub fn build_status_dto(deps: &LlmRouteDeps) -> LlmRouterStatusDto {
    let (provider, model, intel) = deps
        .slot
        .inner
        .read()
        .map(|g| (g.0.clone(), g.1.clone(), g.3))
        .unwrap_or_else(|_| ("local".into(), "echo".into(), false));
    let base_url = deps
        .active_base_url
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let catalog = deps.registry.snapshot();
    let sync = deps.registry.status();
    let configured_providers = list_configured_providers(&catalog, deps.vault.as_deref());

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
        catalog_source: sync.source,
        catalog_synced_at_ms: sync.synced_at_ms,
    }
}
