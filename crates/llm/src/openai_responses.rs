//! Native streaming client for the OpenAI Responses API (`POST /responses`).
//!
//! Encodes `ModelStepRequest` directly into the native Responses wire schema
//! (`instructions`, `input`, `max_output_tokens`, `reasoning: { effort }`, flat
//! function `tools`, `function_call`, `function_call_output`) and parses named
//! Responses SSE events (`response.output_text.delta`,
//! `response.reasoning_summary_text.delta`, `response.output_item.added`,
//! `response.function_call_arguments.delta`, `response.completed`,
//! `response.incomplete`, `response.failed`, `error`) through `agistack-net-guard`.

use std::sync::Arc;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, ResolvedModelRoute, SurfaceModelPort,
};
use agistack_core::agent::session::{CompactStreamFrame, DerivedModelMessage, EpochHeader};
#[cfg(test)]
use agistack_core::agent::session::{ContentBlock, DerivedRole};
use agistack_core::ports::CoreResult;
#[cfg(test)]
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use crate::config::{ImageBlobResolver, LlmProviderConfig};
use crate::error::aborted_error;
use crate::error::{stream_error, LlmErrorCode};
use crate::http_guard::{bridge_cancellation, validate_endpoint};
use crate::openai::{list_openai_models, models_url_for_openai_base};
use agistack_core::agent::session::StopReason;

#[path = "openai_responses_sse.rs"]
mod sse_acc;

pub use sse_acc::OpenAiResponsesAccumulator;

pub struct OpenAiResponsesClient {
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl OpenAiResponsesClient {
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

    pub fn config(&self) -> &LlmProviderConfig {
        &self.config
    }

    pub fn endpoint_url(&self) -> String {
        responses_endpoint_url(&self.config.base_url)
    }

    pub fn models_url(&self) -> String {
        models_url_for_openai_base(&self.config.base_url)
    }

    pub async fn list_models(&self) -> CoreResult<Vec<String>> {
        list_openai_models(&self.config).await
    }

    pub fn build_request_body(&self, req: &ModelStepRequest<'_>) -> Value {
        build_responses_request_body(&self.config, self.image_resolver.as_deref(), req)
    }
}

pub fn responses_endpoint_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/responses") {
        base.to_string()
    } else if let Some(stripped) = base.strip_suffix("/chat/completions") {
        format!("{stripped}/responses")
    } else {
        format!("{base}/responses")
    }
}

pub fn build_responses_request_body(
    config: &LlmProviderConfig,
    image_resolver: Option<&dyn ImageBlobResolver>,
    req: &ModelStepRequest<'_>,
) -> Value {
    crate::wire::Codec::new(config, image_resolver).responses(req)
}

pub(crate) async fn stream_responses_step(
    config: &LlmProviderConfig,
    image_resolver: Option<&dyn ImageBlobResolver>,
    request: &ModelStepRequest<'_>,
    on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    cancel: Option<&LoopCancellation>,
) -> CoreResult<ModelStepOutput> {
    let bridged = bridge_cancellation(cancel);
    if bridged.token.is_cancelled() {
        return Err(aborted_error());
    }

    let url = responses_endpoint_url(&config.base_url);
    let body = crate::policy::body(config, image_resolver, request, &bridged.token, || {
        build_responses_request_body(config, image_resolver, request)
    })
    .await?;

    let mut acc = OpenAiResponsesAccumulator::default();
    crate::stream::consume(
        config,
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
        agistack_core::agent::session::ContentBlock::Text { text } => !text.trim().is_empty(),
        _ => false,
    });
    if out.stop_reason == Some(StopReason::MaxTokens)
        && (!out.tool_calls.is_empty() || !has_visible_text)
    {
        return Err(stream_error(LlmErrorCode::OutputLimit));
    }
    if request.header.model.trim().is_empty() && !config.default_model.trim().is_empty() {
        out.resolved_route = Some(ResolvedModelRoute {
            provider: request.header.provider.clone(),
            model: config.default_model.clone(),
            context_window: None,
        });
    }
    Ok(out)
}

#[async_trait]
impl SurfaceModelPort for OpenAiResponsesClient {
    fn supervision_binding(&self) -> Option<String> {
        self.config.endpoint_binding(&self.endpoint_url())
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
        stream_responses_step(
            &self.config,
            self.image_resolver.as_deref(),
            request,
            on_frame,
            cancel,
        )
        .await
    }
}

#[cfg(test)]
#[path = "openai_responses_tests.rs"]
mod tests;
