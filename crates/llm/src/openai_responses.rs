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
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
};
use agistack_core::ports::CoreResult;
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::config::{ImageBlobResolver, LlmProviderConfig};
use crate::error::aborted_error;
use crate::error::{stream_error, LlmErrorCode};
use crate::http_guard::{bridge_cancellation, validate_endpoint};
use crate::openai::{list_openai_models, models_url_for_openai_base, resolve_openai_image_url};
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
    let model = if req.header.model.trim().is_empty() {
        config.default_model.clone()
    } else {
        req.header.model.clone()
    };

    let mut seen_non_system = false;
    let mut leading_instructions = Vec::new();
    let mut input = Vec::new();

    for msg in req.messages {
        match msg.role {
            DerivedRole::System => {
                let text = join_non_thinking_text(&msg.content);
                if text.is_empty() {
                    continue;
                }
                if !seen_non_system {
                    leading_instructions.push(text);
                } else {
                    input.push(json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{ "type": "input_text", "text": text }],
                    }));
                }
            }
            DerivedRole::User => {
                seen_non_system = true;
                let mut parts = encode_input_parts(&msg.content, image_resolver);
                if parts.is_empty() {
                    parts.push(json!({ "type": "input_text", "text": "" }));
                }
                input.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": parts,
                }));
            }
            DerivedRole::Assistant => {
                seen_non_system = true;
                let assistant_parts: Vec<Value> = msg
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } if !text.is_empty() => {
                            Some(json!({ "type": "output_text", "text": text }))
                        }
                        ContentBlock::Text { .. } => None,
                        ContentBlock::SpillPreview {
                            spill_id, preview, ..
                        } => Some(json!({
                            "type": "output_text",
                            "text": format!("[spill:{spill_id}]\n{preview}"),
                        })),
                        ContentBlock::ImageRef { .. } => Some(json!({
                            "type": "output_text",
                            "text": "[Earlier image omitted]",
                        })),
                        ContentBlock::Thinking { .. } => None,
                    })
                    .collect();
                if !assistant_parts.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": assistant_parts,
                    }));
                }
                for tc in &msg.tool_calls {
                    let args = if tc.raw_arguments.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        tc.raw_arguments.clone()
                    };
                    input.push(json!({
                        "type": "function_call",
                        "call_id": tc.call_id,
                        "name": tc.name,
                        "arguments": args,
                    }));
                }
            }
            DerivedRole::Tool => {
                seen_non_system = true;
                let has_live_images = msg.content.iter().any(|b| {
                    matches!(
                        b,
                        ContentBlock::ImageRef {
                            offloaded: false,
                            ..
                        }
                    )
                });
                let output = if has_live_images {
                    Value::Array(encode_input_parts(&msg.content, image_resolver))
                } else {
                    Value::String(join_non_thinking_text(&msg.content))
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": msg.call_id.clone().unwrap_or_default(),
                    "output": output,
                }));
            }
        }
    }

    let mut body = json!({
        "model": model,
        "input": input,
        "stream": true,
    });

    if !leading_instructions.is_empty() {
        body["instructions"] = json!(leading_instructions.join("\n\n"));
    }
    if let Some(max_tokens) = req.header.max_tokens.or(config.default_max_tokens) {
        body["max_output_tokens"] = json!(max_tokens);
    }
    if let Some(temp) = config.default_temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(effort) = req
        .header
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body["reasoning"] = json!({ "effort": effort });
    }
    if !req.tools.is_empty() {
        body["tools"] = json!(req
            .tools
            .iter()
            .map(encode_responses_tool)
            .collect::<Vec<_>>());
        body["parallel_tool_calls"] = json!(!req.tools.iter().any(|t| t.exclusive));
    }
    body
}

fn encode_responses_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
    })
}

fn join_non_thinking_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(format!("[spill:{spill_id}]\n{preview}")),
            ContentBlock::ImageRef { .. } => Some("[Earlier image omitted]".to_string()),
            ContentBlock::Thinking { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn encode_input_parts(
    blocks: &[ContentBlock],
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(json!({ "type": "input_text", "text": text })),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(json!({
                "type": "input_text",
                "text": format!("[spill:{spill_id}]\n{preview}"),
            })),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => {
                if *offloaded {
                    Some(json!({ "type": "input_text", "text": "[Earlier image omitted]" }))
                } else {
                    let url = resolve_openai_image_url(media_id, mime_type, image_resolver);
                    Some(json!({ "type": "input_image", "image_url": url }))
                }
            }
            ContentBlock::Thinking { .. } => None,
        })
        .collect()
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
    let body = build_responses_request_body(config, image_resolver, request);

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
    if out.stop_reason == Some(StopReason::MaxTokens) {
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
