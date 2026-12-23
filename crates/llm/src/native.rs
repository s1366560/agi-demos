use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::ports::CoreResult;

pub use crate::anthropic::{AnthropicClient, AnthropicStreamAccumulator};
pub use crate::broker::{
    AutoBroker, ModelTarget, ModelTargetMeta, RoutingAuditHook, RoutingAuditRecord,
};
pub use crate::config::{
    ImageBlobResolver, LlmProviderConfig, ProviderKind, DEFAULT_CONNECT_TIMEOUT_SECS,
    DEFAULT_OLLAMA_BASE_URL, DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
};
pub use crate::embeddings::{EmbeddingApiFlavor, HttpEmbeddingClient, LocalHashEmbedder};
pub use crate::error::LlmErrorCode;
pub use crate::models_dev::{
    find_env_key_for_provider, CanonicalModelEntry, CanonicalModelOffering,
    ModelsDevCanonicalModel, ModelsDevCatalog, ModelsDevCost, ModelsDevLimit, ModelsDevModalities,
    ModelsDevModel, ModelsDevModelProviderOverride, ModelsDevProvider, ModelsDevRegistry,
    ModelsDevSyncStatus, ResolvedModelConfig, ResolvedProviderEndpoint,
    DEFAULT_MODELS_DEV_BASE_URL,
};
pub use crate::network::{diagnose_network, NetworkDiagnosis, NetworkPolicy};
pub use crate::openai::{OpenAiCompatibleClient, OpenAiStreamAccumulator};
pub use crate::openai_responses::{
    build_responses_request_body, OpenAiResponsesAccumulator, OpenAiResponsesClient,
};
pub use crate::realtime::{
    GeminiLiveBroker, OpenAiRealtimeBroker, RealtimeClientFrame, RealtimeModelBroker,
    RealtimeServerEvent, RealtimeSession, RealtimeSessionConfig,
};
pub use crate::sse::{SseEvent, SseParser};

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
