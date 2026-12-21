//! Native multi-turn streaming OpenAI-compatible client (Chat Completions + Responses).
//!
//! Supports OpenAI, DeepSeek, Gemini (OpenAI-compatible endpoint), DashScope,
//! OpenRouter, Ollama, and vLLM. Emits live `CompactStreamFrame`s as SSE deltas
//! arrive, accumulates parallel indexed `tool_calls`, honors cooperative
//! `LoopCancellation`, enforces idle stream watchdogs, and extracts real
//! `TokenUsage` (`prompt_tokens`, `completion_tokens`, `cached_tokens`).

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, ResolvedModelRoute, SurfaceModelPort,
};
#[cfg(test)]
use agistack_core::agent::session::DerivedRole;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, StopReason, TokenUsage,
    ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::read_response_json_strict;
use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

use crate::config::{ImageBlobResolver, LlmProviderConfig, ProviderKind};
use crate::error::{aborted_error, classify_http_error, empty_response_error};
use crate::error::{stream_error, LlmErrorCode};
use crate::http_guard::{
    bridge_cancellation, read_error_snippet, send_model_request, validate_endpoint,
    LLM_MODELS_MAX_BYTES,
};

pub struct OpenAiCompatibleClient {
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl OpenAiCompatibleClient {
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

    /// Probe `GET {base_url}/models` to verify connectivity and discover available model IDs.
    pub async fn list_models(&self) -> CoreResult<Vec<String>> {
        list_openai_models(&self.config).await
    }

    /// Encode `DerivedModelMessage`s and `ToolDefinition`s into the Chat Completions wire body.
    pub fn build_chat_request_body(&self, req: &ModelStepRequest<'_>) -> Value {
        let mut body =
            crate::wire::Codec::new(&self.config, self.image_resolver.as_deref()).chat(req);
        body["stream_options"] = serde_json::json!({"include_usage":true});
        body
    }

    fn endpoint_url(&self) -> String {
        let base = self.config.base_url.trim().trim_end_matches('/');
        match self.config.kind {
            ProviderKind::OpenAiResponses => {
                crate::openai_responses::responses_endpoint_url(&self.config.base_url)
            }
            _ => {
                if base.ends_with("/chat/completions") {
                    base.to_string()
                } else {
                    format!("{base}/chat/completions")
                }
            }
        }
    }
}

pub(crate) fn models_url_for_openai_base(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/models") {
        base.to_string()
    } else if let Some(stripped) = base.strip_suffix("/responses") {
        format!("{stripped}/models")
    } else if let Some(stripped) = base.strip_suffix("/chat/completions") {
        format!("{stripped}/models")
    } else {
        format!("{base}/models")
    }
}

pub(crate) async fn list_openai_models(config: &LlmProviderConfig) -> CoreResult<Vec<String>> {
    let url = models_url_for_openai_base(&config.base_url);
    let resp = send_model_request(config, &url, None).await?;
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
    } else if let Some(arr) = body.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(name) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            {
                models.push(name.to_string());
            }
        }
    }
    models.sort();
    models.dedup();
    Ok(models)
}

#[derive(Default)]
struct ToolCallAcc {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct OpenAiStreamAccumulator {
    text: String,
    thinking: String,
    tool_calls: BTreeMap<usize, ToolCallAcc>,
    frames: Vec<CompactStreamFrame>,
    usage: Option<TokenUsage>,
    stop_reason: Option<StopReason>,
    refused: bool,
}

fn chat_error(payload: &Value) -> CoreError {
    let problem = payload.get("error").unwrap_or(payload);
    crate::error::classify_stream_error(
        problem
            .get("code")
            .or_else(|| problem.get("type"))
            .and_then(Value::as_str),
        problem
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

impl OpenAiStreamAccumulator {
    pub fn apply_chunk(
        &mut self,
        payload: &Value,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) -> CoreResult<()> {
        if payload.get("error").is_some_and(|v| !v.is_null()) || payload["type"] == "error" {
            return Err(chat_error(payload));
        }
        if let Some(usage) = payload.get("usage").and_then(Value::as_object) {
            let prompt_tokens = usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let completion_tokens = usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cached_tokens = usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
                .unwrap_or(0);
            self.usage = Some(TokenUsage {
                prompt_tokens,
                completion_tokens,
                cached_tokens,
                cache_write_tokens: 0,
            });
        }

        let choices = payload
            .get("choices")
            .and_then(Value::as_array)
            .ok_or_else(|| stream_error(LlmErrorCode::InvalidStream))?;
        let Some(choice) = choices.first() else {
            return Ok(());
        };
        if self.stop_reason.is_some() || !choice.is_object() {
            return Err(stream_error(LlmErrorCode::InvalidStream));
        }

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop_reason = Some(match reason {
                "stop" => StopReason::EndTurn,
                "tool_calls" | "function_call" => StopReason::ToolUse,
                "length" => StopReason::MaxTokens,
                "content_filter" => StopReason::Refusal,
                _ => return Err(stream_error(LlmErrorCode::InvalidStream)),
            });
        }

        let Some(delta) = choice.get("delta") else {
            return if self.stop_reason.is_some() {
                Ok(())
            } else {
                Err(stream_error(LlmErrorCode::InvalidStream))
            };
        };
        if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
            self.text.push_str(refusal);
            self.refused = true;
            let frame = CompactStreamFrame::TextDelta {
                text: refusal.to_string(),
            };
            on_frame(frame.clone());
            self.frames.push(frame);
        }

        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
        {
            if !reasoning.is_empty() {
                self.thinking.push_str(reasoning);
                let frame = CompactStreamFrame::ThinkingDelta {
                    text: reasoning.to_string(),
                };
                on_frame(frame.clone());
                self.frames.push(frame);
            }
        }

        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                self.text.push_str(text);
                let frame = CompactStreamFrame::TextDelta {
                    text: text.to_string(),
                };
                on_frame(frame.clone());
                self.frames.push(frame);
            }
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for item in calls {
                let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let acc = self.tool_calls.entry(idx).or_default();
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        if !acc.id.is_empty() && id != acc.id {
                            return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                        }
                        acc.id = id.to_string();
                    }
                }
                if let Some(func) = item.get("function") {
                    let mut name_updated = false;
                    if let Some(name) = func.get("name").and_then(Value::as_str) {
                        if !name.is_empty() {
                            acc.name.push_str(name);
                            name_updated = true;
                        }
                    }
                    let call_id = if acc.id.is_empty() {
                        format!("call_{idx}")
                    } else {
                        acc.id.clone()
                    };
                    let tool_name = (!acc.name.is_empty()).then(|| acc.name.clone());
                    let args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
                    if !args.is_empty() {
                        acc.arguments.push_str(args);
                        let frame = CompactStreamFrame::ToolCallDelta {
                            call_id,
                            name: tool_name,
                            delta: args.to_string(),
                        };
                        on_frame(frame.clone());
                        self.frames.push(frame);
                    } else if name_updated {
                        let frame = CompactStreamFrame::ToolCallDelta {
                            call_id,
                            name: tool_name,
                            delta: String::new(),
                        };
                        on_frame(frame.clone());
                        self.frames.push(frame);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        let reason = self
            .stop_reason
            .ok_or_else(|| stream_error(LlmErrorCode::Interrupted))?;
        let reason = if self.refused {
            StopReason::Refusal
        } else {
            reason
        };
        let mut content = Vec::new();
        if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                text: self.thinking,
                signature: None,
                redacted: false,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        let tool_calls: Vec<ToolCallSpec> = self
            .tool_calls
            .into_values()
            .map(|acc| ToolCallSpec {
                call_id: acc.id,
                name: acc.name,
                raw_arguments: acc.arguments,
            })
            .collect();
        crate::stream::validate_calls(reason, &tool_calls)?;
        if content.is_empty() && tool_calls.is_empty() && reason == StopReason::EndTurn {
            return Err(empty_response_error(provider, model));
        }

        let stop_reason = Some(reason);
        Ok(ModelStepOutput {
            content,
            tool_calls,
            stream: self.frames,
            usage: self.usage,
            stop_reason,
            resolved_route: None,
        })
    }
}

#[async_trait]
impl SurfaceModelPort for OpenAiCompatibleClient {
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
        let bridged = bridge_cancellation(cancel);
        if bridged.token.is_cancelled() {
            return Err(aborted_error());
        }

        if self.config.kind == ProviderKind::OpenAiResponses {
            return crate::openai_responses::stream_responses_step(
                &self.config,
                self.image_resolver.as_deref(),
                request,
                on_frame,
                cancel,
            )
            .await;
        }

        let url = self.endpoint_url();
        let body = crate::policy::body(
            &self.config,
            self.image_resolver.as_deref(),
            request,
            &bridged.token,
            || self.build_chat_request_body(request),
        )
        .await?;

        let mut acc = OpenAiStreamAccumulator::default();
        crate::stream::consume(
            &self.config,
            &url,
            &body,
            &bridged.token,
            on_frame,
            |event, payload, sink| {
                if event == Some("error") {
                    return Err(chat_error(payload));
                }
                acc.apply_chunk(payload, sink)?;
                Ok(false)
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
#[path = "openai_tests.rs"]
mod tests;
