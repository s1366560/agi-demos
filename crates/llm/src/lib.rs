//! `agistack-llm`: native multi-turn streaming LLM adapters implementing
//! `agistack_core::agent::loop_driver::SurfaceModelPort`.
//!
//! Supports OpenAI (Chat Completions + Responses), Anthropic Messages (with
//! ephemeral `cache_control` breakpoints), DeepSeek, and Gemini without any
//! Python LiteLLM hop.

pub mod anthropic;
pub mod broker;
pub mod config;
pub mod error;
pub mod openai;
pub mod sse;

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::ports::CoreResult;

pub use anthropic::{AnthropicClient, AnthropicStreamAccumulator};
pub use broker::{AutoBroker, ModelTarget, ModelTargetMeta, RoutingAuditRecord};
pub use config::{
    LlmProviderConfig, ProviderKind, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
};
pub use error::LlmErrorCode;
pub use openai::{OpenAiCompatibleClient, OpenAiStreamAccumulator};
pub use sse::{SseEvent, SseParser};

/// Construct a concrete streaming `SurfaceModelPort` from `LlmProviderConfig`.
pub fn build_surface_model(config: LlmProviderConfig) -> CoreResult<Arc<dyn SurfaceModelPort>> {
    match config.kind {
        ProviderKind::Anthropic => Ok(Arc::new(AnthropicClient::new(config)?)),
        ProviderKind::OpenAi
        | ProviderKind::OpenAiResponses
        | ProviderKind::DeepSeek
        | ProviderKind::Gemini => Ok(Arc::new(OpenAiCompatibleClient::new(config)?)),
    }
}
