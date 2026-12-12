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
use agistack_core::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole,
    EpochHeader,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{read_response_json_strict, validate_url_static, ValidatedHttpClient};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::config::{ImageBlobResolver, LlmProviderConfig};
use crate::error::{aborted_error, classify_http_error};
use crate::http_guard::{
    bridge_cancellation, next_chunk_cancellable, probe_policy, race_cancel, read_error_snippet,
    stream_policy, LLM_MODELS_MAX_BYTES,
};
use crate::sse::SseParser;

#[path = "anthropic_sse.rs"]
mod sse_acc;

use sse_acc::dispatch_anthropic_sse;
pub use sse_acc::AnthropicStreamAccumulator;

const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicClient {
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl AnthropicClient {
    pub fn new(config: LlmProviderConfig) -> CoreResult<Self> {
        validate_url_static(&config.base_url, &stream_policy(config.allow_loopback))
            .map_err(|e| CoreError::Llm(e.to_string()))?;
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
        let (http, parsed) = ValidatedHttpClient::new(probe_policy(self.config.allow_loopback))
            .prepare_url(&url)
            .await
            .map_err(|e| CoreError::Llm(e.to_string()))?;
        let mut req = http
            .get(parsed)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION);
        for (k, v) in &self.config.extra_headers {
            req = req.header(k, v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Llm(format!("anthropic model probe failed: {e}")))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = read_error_snippet(resp).await;
            return Err(classify_http_error(status, &err_body));
        }
        let body: Value = read_response_json_strict(resp, LLM_MODELS_MAX_BYTES)
            .await
            .map_err(|e| CoreError::Llm(format!("invalid anthropic /models json: {e}")))?;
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
        let model = if req.header.model.trim().is_empty() {
            self.config.default_model.clone()
        } else {
            req.header.model.clone()
        };
        let max_tokens = req
            .header
            .max_tokens
            .or(self.config.default_max_tokens)
            .unwrap_or(8192);

        let cache_system = req.cache_hints.contains(&CacheControlHint::SystemPrefix);
        let cache_tools = req.cache_hints.contains(&CacheControlHint::ToolDefinitions);
        let cache_last_user = req.cache_hints.contains(&CacheControlHint::LastUserTurn);

        let resolver = self.image_resolver.as_deref();
        let mut system_blocks: Vec<Value> = Vec::new();
        let mut messages: Vec<Value> = Vec::new();

        for msg in req.messages {
            match msg.role {
                DerivedRole::System => {
                    for block in &msg.content {
                        let text = content_block_text(block);
                        if !text.is_empty() {
                            system_blocks.push(json!({ "type": "text", "text": text }));
                        }
                    }
                }
                DerivedRole::User => {
                    let blocks = encode_anthropic_blocks(&msg.content, resolver, false);
                    append_merged_message(&mut messages, "user", blocks);
                }
                DerivedRole::Assistant => {
                    let mut blocks = encode_anthropic_blocks(&msg.content, resolver, true);
                    for tc in &msg.tool_calls {
                        let input: Value =
                            serde_json::from_str(&tc.raw_arguments).unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.call_id,
                            "name": tc.name,
                            "input": input,
                        }));
                    }
                    append_merged_message(&mut messages, "assistant", blocks);
                }
                DerivedRole::Tool => {
                    let content = encode_anthropic_blocks(&msg.content, resolver, false);
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": msg.call_id.clone().unwrap_or_default(),
                        "is_error": msg.is_error,
                        "content": content,
                    });
                    append_merged_message(&mut messages, "user", vec![block]);
                }
            }
        }

        if cache_system {
            if let Some(last) = system_blocks.last_mut() {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
        }

        if cache_last_user {
            if let Some(last_user) = messages
                .iter_mut()
                .rev()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
            {
                if let Some(arr) = last_user.get_mut("content").and_then(Value::as_array_mut) {
                    if let Some(last_block) = arr.last_mut() {
                        last_block["cache_control"] = json!({ "type": "ephemeral" });
                    }
                }
            }
        }

        let mut body = json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": messages,
            "stream": true,
        });

        if !system_blocks.is_empty() {
            body["system"] = Value::Array(system_blocks);
        }

        if let Some(temp) = self.config.default_temperature {
            body["temperature"] = json!(temp);
        }

        if !req.tools.is_empty() {
            let mut tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.input_schema,
                    })
                })
                .collect();
            if cache_tools {
                if let Some(last) = tools.last_mut() {
                    last["cache_control"] = json!({ "type": "ephemeral" });
                }
            }
            body["tools"] = Value::Array(tools);
        }

        body
    }
}

fn content_block_text(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text { text } => text.clone(),
        ContentBlock::SpillPreview {
            spill_id, preview, ..
        } => format!("[spill:{spill_id}]\n{preview}"),
        ContentBlock::ImageRef { .. } => "[Earlier image omitted]".to_string(),
        ContentBlock::Thinking { .. } => String::new(),
    }
}

fn encode_anthropic_blocks(
    blocks: &[ContentBlock],
    image_resolver: Option<&dyn ImageBlobResolver>,
    allow_thinking: bool,
) -> Vec<Value> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(json!({ "type": "text", "text": text })),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => Some(json!({
                "type": "text",
                "text": format!("[spill:{spill_id}]\n{preview}")
            })),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => {
                if *offloaded {
                    Some(json!({ "type": "text", "text": "[Earlier image omitted]" }))
                } else if let Some((resolved_mime, b64)) =
                    image_resolver.and_then(|r| r.resolve_image_base64(media_id).ok().flatten())
                {
                    Some(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": resolved_mime,
                            "data": b64,
                        }
                    }))
                } else {
                    Some(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": media_id,
                        }
                    }))
                }
            }
            ContentBlock::Thinking {
                text,
                signature,
                redacted,
            } => {
                if !allow_thinking {
                    return None;
                }
                if *redacted {
                    let data = if !text.is_empty() {
                        Some(text.as_str())
                    } else {
                        signature.as_deref().filter(|s| !s.is_empty())
                    };
                    data.map(|d| json!({ "type": "redacted_thinking", "data": d }))
                } else {
                    // Anthropic Messages API rejects unsigned thinking blocks with HTTP 400
                    // ("thinking.signature: Field required"). Omit unsigned thinking blocks
                    // (e.g., from cross-provider turns like DeepSeek/OpenAI) safely.
                    signature.as_deref().filter(|s| !s.is_empty()).map(|sig| {
                        json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        })
                    })
                }
            }
        })
        .collect()
}

fn append_merged_message(messages: &mut Vec<Value>, role: &str, mut blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) {
                arr.append(&mut blocks);
                return;
            }
        }
    }
    messages.push(json!({ "role": role, "content": blocks }));
}

#[async_trait]
impl SurfaceModelPort for AnthropicClient {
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
        let body = self.build_messages_request_body(request);

        let (http, parsed) = race_cancel(
            &bridged.token,
            ValidatedHttpClient::new(stream_policy(self.config.allow_loopback))
                .prepare_streaming_url(&url),
        )
        .await?
        .map_err(|e| CoreError::Llm(e.to_string()))?;

        let mut req_builder = http
            .post(parsed)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body);

        for (k, v) in &self.config.extra_headers {
            req_builder = req_builder.header(k, v);
        }

        let resp = race_cancel(&bridged.token, req_builder.send())
            .await?
            .map_err(|e| CoreError::Llm(format!("HTTP request failed: {e}")))?;

        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = race_cancel(&bridged.token, read_error_snippet(resp)).await?;
            return Err(classify_http_error(status, &err_body));
        }

        let mut parser = SseParser::new();
        let mut acc = AnthropicStreamAccumulator::default();
        let mut stream = resp.bytes_stream();
        let idle_timeout = self.config.idle_timeout();

        while let Some(chunk) =
            next_chunk_cancellable(&mut stream, idle_timeout, &bridged.token).await?
        {
            for ev in parser.push(&chunk) {
                if bridged.token.is_cancelled() {
                    return Err(aborted_error());
                }
                dispatch_anthropic_sse(&mut acc, ev, on_frame)?;
            }
        }

        if bridged.token.is_cancelled() {
            return Err(aborted_error());
        }

        for ev in parser.finish() {
            dispatch_anthropic_sse(&mut acc, ev, on_frame)?;
        }

        let mut out = acc.finalize(&request.header.provider, &request.header.model)?;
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
