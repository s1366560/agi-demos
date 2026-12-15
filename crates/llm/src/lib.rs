//! `agistack-llm`: native multi-turn streaming LLM adapters implementing
//! `agistack_core::agent::loop_driver::SurfaceModelPort`.
//!
//! Supports OpenAI (Chat Completions + Responses), Anthropic Messages (with
//! ephemeral `cache_control` breakpoints), DeepSeek, Gemini, Ollama, and custom
//! OpenAI-compatible gateways with local multimodal image blob hydration.

pub mod anthropic;
pub mod broker;
pub mod config;
pub mod echo;
pub mod embeddings;
pub mod error;
pub(crate) mod http_guard;
pub mod models_dev;
mod network;
pub mod openai;
pub mod openai_responses;
pub mod sse;
mod stream;

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::ports::CoreResult;

pub use anthropic::{AnthropicClient, AnthropicStreamAccumulator};
pub use broker::{AutoBroker, ModelTarget, ModelTargetMeta, RoutingAuditHook, RoutingAuditRecord};
pub use config::{
    ImageBlobResolver, LlmProviderConfig, ProviderKind, DEFAULT_CONNECT_TIMEOUT_SECS,
    DEFAULT_OLLAMA_BASE_URL, DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
};
pub use embeddings::{EmbeddingApiFlavor, HttpEmbeddingClient, LocalHashEmbedder};
pub use error::LlmErrorCode;
pub use models_dev::{
    find_env_key_for_provider, CanonicalModelEntry, CanonicalModelOffering,
    ModelsDevCanonicalModel, ModelsDevCatalog, ModelsDevCost, ModelsDevLimit, ModelsDevModalities,
    ModelsDevModel, ModelsDevModelProviderOverride, ModelsDevProvider, ModelsDevRegistry,
    ModelsDevSyncStatus, ResolvedModelConfig, ResolvedProviderEndpoint,
    DEFAULT_MODELS_DEV_BASE_URL,
};
pub use network::{diagnose_network, NetworkDiagnosis, NetworkPolicy};
pub use openai::{OpenAiCompatibleClient, OpenAiStreamAccumulator};
pub use openai_responses::{
    build_responses_request_body, OpenAiResponsesAccumulator, OpenAiResponsesClient,
};
pub use sse::{SseEvent, SseParser};

/// Construct a concrete streaming `SurfaceModelPort` from `LlmProviderConfig`.
pub fn build_surface_model(config: LlmProviderConfig) -> CoreResult<Arc<dyn SurfaceModelPort>> {
    build_surface_model_with_media(config, None)
}

/// Construct a streaming `SurfaceModelPort` wired with a local `ImageBlobResolver`
/// so local `data_dir/blobs/<sha256>` screenshots hydrate into real Vision payloads.
pub fn build_surface_model_with_media(
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
) -> CoreResult<Arc<dyn SurfaceModelPort>> {
    match config.kind {
        ProviderKind::Anthropic => {
            let mut client = AnthropicClient::new(config)?;
            if let Some(resolver) = image_resolver {
                client = client.with_image_resolver(resolver);
            }
            Ok(Arc::new(client))
        }
        ProviderKind::OpenAiResponses => {
            let mut client = OpenAiResponsesClient::new(config)?;
            if let Some(resolver) = image_resolver {
                client = client.with_image_resolver(resolver);
            }
            Ok(Arc::new(client))
        }
        ProviderKind::OpenAi
        | ProviderKind::DeepSeek
        | ProviderKind::Gemini
        | ProviderKind::Ollama
        | ProviderKind::OpenAiCompatible => {
            let mut client = OpenAiCompatibleClient::new(config)?;
            if let Some(resolver) = image_resolver {
                client = client.with_image_resolver(resolver);
            }
            Ok(Arc::new(client))
        }
    }
}

/// Probe connectivity and list available models for OpenAI-compatible/Ollama/Anthropic endpoints.
pub async fn probe_provider_models(config: &LlmProviderConfig) -> CoreResult<Vec<String>> {
    match config.kind {
        ProviderKind::Anthropic => {
            let client = AnthropicClient::new(config.clone())?;
            client.list_models().await
        }
        ProviderKind::OpenAiResponses => {
            let client = OpenAiResponsesClient::new(config.clone())?;
            client.list_models().await
        }
        _ => {
            let client = OpenAiCompatibleClient::new(config.clone())?;
            client.list_models().await
        }
    }
}
