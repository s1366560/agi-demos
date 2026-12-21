//! Native multi-turn streaming Anthropic Messages client (Claude + DeepSeek
//! Anthropic-compatible endpoint) with prompt caching (`cache_control`).
//!
//! Emits live `TextDelta`, `ThinkingDelta`, and `ToolCallDelta` frames via
//! `on_frame`, extracts real `TokenUsage` including `cached_tokens`
//! (`cache_read_input_tokens`) and `cache_write_tokens` (`cache_creation_input_tokens`),
//! and places ephemeral cache breakpoints on static system prefix, tool catalog,
//! and the last user turn.

use std::sync::Arc;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, ResolvedModelRoute, SurfaceModelPort,
};
#[cfg(test)]
use agistack_core::agent::session::{CacheControlHint, DerivedRole};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::read_response_json_strict;
use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use crate::config::{ImageBlobResolver, LlmProviderConfig};
use crate::error::{aborted_error, classify_http_error};
use crate::error::{stream_error, LlmErrorCode};
use crate::http_guard::{
    bridge_cancellation, read_error_snippet, send_model_request, validate_endpoint,
    LLM_MODELS_MAX_BYTES,
};
use agistack_core::agent::session::StopReason;

#[path = "anthropic_sse.rs"]
mod sse_acc;

pub use sse_acc::AnthropicStreamAccumulator;

pub struct AnthropicClient {
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl AnthropicClient {
    pub fn new(config: LlmProviderConfig) -> CoreResult<Self> {
        validate_endpoint(&config)?;
        Ok(Self {
            config,
            image_resolver: None,
        })
    }

    pub fn with_image_resolver(mut self, resolver: Arc<dyn ImageBlobResolver>) -> Self {
        self.image_resolver = Some(resolver);
        self
    }

    pub fn messages_url(&self) -> String {
        let base = self.config.base_url.trim().trim_end_matches('/');
        if base.ends_with("/messages") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        }
    }

    pub fn models_url(&self) -> String {
        let base = self.config.base_url.trim().trim_end_matches('/');
        if base.ends_with("/models") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/models")
        } else {
            format!("{base}/v1/models")
        }
    }

    /// Probe `GET {base_url}/v1/models` with `x-api-key` and `anthropic-version`.
    pub async fn list_models(&self) -> CoreResult<Vec<String>> {
        let url = self.models_url();
        let resp = send_model_request(&self.config, &url, None).await?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = read_error_snippet(resp).await;
            return Err(classify_http_error(status, &err_body));
        }
        let body: Value = read_response_json_strict(resp, LLM_MODELS_MAX_BYTES)
            .await
            .map_err(|_| CoreError::Llm("INVALID_STREAM: invalid model list".into()))?;
        let mut models = Vec::new();
        if let Some(arr) = body.get("data").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    models.push(id.to_string());
                }
            }
        }
        models.sort();
        models.dedup();
        Ok(models)
    }

    pub fn build_messages_request_body(&self, req: &ModelStepRequest<'_>) -> Value {
        crate::wire::Codec::new(&self.config, self.image_resolver.as_deref()).messages(req)
    }
}

#[async_trait]
impl SurfaceModelPort for AnthropicClient {
    fn supervision_binding(&self) -> Option<String> {
        self.config.endpoint_binding(&self.messages_url())
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let req = ModelStepRequest {
            header,
            messages,
            tools: &[],
            cache_hints: Vec::new(),
            turn: 1,
            step: 1,
        };
        self.stream_step(&req, &|_| {}, None).await
    }

    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        let bridged = bridge_cancellation(cancel);
        if bridged.token.is_cancelled() {
            return Err(aborted_error());
        }

        let url = self.messages_url();
        let body = crate::policy::body(
            &self.config,
            self.image_resolver.as_deref(),
            request,
            &bridged.token,
            || self.build_messages_request_body(request),
        )
        .await?;

        let mut acc = AnthropicStreamAccumulator::default();
        crate::stream::consume(
            &self.config,
            &url,
            &body,
            &bridged.token,
            on_frame,
            |event, payload, sink| {
                acc.apply_event(event, payload, sink)?;
                Ok(acc.terminal())
            },
        )
        .await?;
        let mut out = acc.finalize(&request.header.provider, &request.header.model)?;
        let has_visible_text = out.content.iter().any(|b| match b {
            ContentBlock::Text { text } => !text.trim().is_empty(),
            _ => false,
        });
        if out.stop_reason == Some(StopReason::MaxTokens)
            && (!out.tool_calls.is_empty() || !has_visible_text)
        {
            return Err(stream_error(LlmErrorCode::OutputLimit));
        }
        if request.header.model.trim().is_empty() && !self.config.default_model.trim().is_empty() {
            out.resolved_route = Some(ResolvedModelRoute {
                provider: request.header.provider.clone(),
                model: self.config.default_model.clone(),
                context_window: None,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
