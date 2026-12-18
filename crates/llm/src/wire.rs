//! Pure provider encoders shared by native clients and a standalone Wasm
//! model policy. No provider configuration, sockets or credential access.
use agistack_core::{
    agent::{
        loop_driver::ModelStepRequest,
        session::{CacheControlHint, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader},
    },
    ports::CoreResult,
    tool_definition::ToolDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod chat;
mod messages;
mod responses;

/// Resolves a local content-addressed `media_id` (e.g. `att-xxxx` backed by
/// `data_dir/blobs/<sha256>`) into `(mime_type, base64_data)` right before
/// encoding a multimodal LLM request.
pub trait ImageBlobResolver: Send + Sync {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>>;
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Chat,
    Responses,
    Anthropic,
}

/// A projection of one model step. Exclusive is supplied separately because
/// ToolDefinition intentionally omits ephemeral execution policy on the wire.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInput {
    pub kind: Protocol,
    pub header: EpochHeader,
    pub temperature: Option<f32>,
    pub messages: Vec<DerivedModelMessage>,
    pub tools: Vec<ToolDefinition>,
    pub exclusive: bool,
    pub cache_hints: Vec<CacheControlHint>,
}

impl ModelInput {
    pub fn encode(mut self) -> Value {
        if let Some(first) = self.tools.first_mut() {
            first.exclusive = self.exclusive;
        }
        let request = ModelStepRequest {
            header: &self.header,
            messages: &self.messages,
            tools: &self.tools,
            cache_hints: self.cache_hints,
            turn: 0,
            step: 0,
        };
        let codec = Codec {
            default_model: &self.header.model,
            default_max_tokens: None,
            default_temperature: self.temperature,
            image_resolver: None,
        };
        match self.kind {
            Protocol::Chat => codec.chat(&request),
            Protocol::Anthropic => codec.messages(&request),
            Protocol::Responses => codec.responses(&request),
        }
    }
}

pub(crate) struct Codec<'a> {
    default_model: &'a str,
    default_temperature: Option<f32>,
    default_max_tokens: Option<u32>,
    image_resolver: Option<&'a dyn ImageBlobResolver>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> Codec<'a> {
    pub(crate) fn new(
        config: &'a crate::LlmProviderConfig,
        resolver: Option<&'a dyn ImageBlobResolver>,
    ) -> Self {
        Self {
            default_model: &config.default_model,
            default_temperature: config.default_temperature,
            default_max_tokens: config.default_max_tokens,
            image_resolver: resolver,
        }
    }
}

pub(crate) use chat::resolve_openai_image_url;
