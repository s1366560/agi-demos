//! Native multi-turn streaming Anthropic Messages client (Claude + DeepSeek
//! Anthropic-compatible endpoint) with prompt caching (`cache_control`).
//!
//! Emits live `TextDelta`, `ThinkingDelta`, and `ToolCallDelta` frames via
//! `on_frame`, extracts real `TokenUsage` including `cached_tokens`
//! (`cache_read_input_tokens`) and `cache_write_tokens` (`cache_creation_input_tokens`),
//! and places ephemeral cache breakpoints on static system prefix, tool catalog,
//! and the last user turn.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole,
    EpochHeader, StopReason, TokenUsage, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{read_response_json_strict, validate_url_static, ValidatedHttpClient};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Value};

use crate::config::{ImageBlobResolver, LlmProviderConfig};
use crate::error::{
    aborted_error, classify_http_error, classify_stream_error, empty_response_error,
    stream_idle_timeout_error,
};
use crate::http_guard::{probe_policy, read_error_snippet, stream_policy, LLM_MODELS_MAX_BYTES};
use crate::sse::SseParser;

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

#[derive(Default)]
struct AnthropicToolAcc {
    id: String,
    name: String,
    arguments: String,
}

enum AnthropicBlockAcc {
    Text(String),
    Thinking {
        text: String,
        signature: String,
        redacted: bool,
    },
    ToolUse(AnthropicToolAcc),
}

#[derive(Default)]
pub struct AnthropicStreamAccumulator {
    blocks: BTreeMap<usize, AnthropicBlockAcc>,
    frames: Vec<CompactStreamFrame>,
    uncached_input_tokens: u64,
    usage: TokenUsage,
    saw_usage: bool,
    stop_reason: Option<StopReason>,
    terminal_error: Option<CoreError>,
}

impl AnthropicStreamAccumulator {
    fn apply_usage_object(&mut self, u: &serde_json::Map<String, Value>) {
        self.saw_usage = true;
        if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
            self.uncached_input_tokens = self.uncached_input_tokens.max(v);
        }
        if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.usage.cached_tokens = self.usage.cached_tokens.max(v);
        }
        if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
            self.usage.cache_write_tokens = self.usage.cache_write_tokens.max(v);
        }
        if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
            self.usage.completion_tokens = self.usage.completion_tokens.max(v);
        }
        self.usage.prompt_tokens = self
            .uncached_input_tokens
            .saturating_add(self.usage.cached_tokens)
            .saturating_add(self.usage.cache_write_tokens);
    }

    pub fn apply_event(
        &mut self,
        event_type: Option<&str>,
        payload: &Value,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) -> CoreResult<()> {
        let event_name = event_type.map(str::trim).filter(|s| !s.is_empty());
        let payload_type = payload
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let kind = event_name.or(payload_type).unwrap_or("");
        if event_name == Some("error") || payload_type == Some("error") {
            let err_obj = payload.get("error").unwrap_or(payload);
            let code = err_obj
                .get("type")
                .or_else(|| err_obj.get("code"))
                .and_then(Value::as_str);
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| payload.get("message").and_then(Value::as_str))
                .or_else(|| err_obj.as_str())
                .unwrap_or("Anthropic stream error");
            self.terminal_error = Some(classify_stream_error(code, message));
            return Err(classify_stream_error(code, message));
        }
        match kind {
            "message_start" => {
                if let Some(u) = payload
                    .get("message")
                    .and_then(|m| m.get("usage"))
                    .and_then(Value::as_object)
                {
                    self.apply_usage_object(u);
                }
            }
            "content_block_start" => {
                let idx = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(cb) = payload.get("content_block") else {
                    return Ok(());
                };
                match cb.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let initial = cb.get("text").and_then(Value::as_str).unwrap_or("");
                        self.blocks
                            .insert(idx, AnthropicBlockAcc::Text(initial.to_string()));
                        if !initial.is_empty() {
                            let f = CompactStreamFrame::TextDelta {
                                text: initial.to_string(),
                            };
                            on_frame(f.clone());
                            self.frames.push(f);
                        }
                    }
                    Some("thinking") => {
                        let initial = cb.get("thinking").and_then(Value::as_str).unwrap_or("");
                        let initial_sig = cb.get("signature").and_then(Value::as_str).unwrap_or("");
                        self.blocks.insert(
                            idx,
                            AnthropicBlockAcc::Thinking {
                                text: initial.to_string(),
                                signature: initial_sig.to_string(),
                                redacted: false,
                            },
                        );
                        if !initial.is_empty() {
                            let f = CompactStreamFrame::ThinkingDelta {
                                text: initial.to_string(),
                            };
                            on_frame(f.clone());
                            self.frames.push(f);
                        }
                    }
                    Some("redacted_thinking") => {
                        let data = cb.get("data").and_then(Value::as_str).unwrap_or("");
                        self.blocks.insert(
                            idx,
                            AnthropicBlockAcc::Thinking {
                                text: data.to_string(),
                                signature: String::new(),
                                redacted: true,
                            },
                        );
                    }
                    Some("tool_use") => {
                        let id = cb
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = cb
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.blocks.insert(
                            idx,
                            AnthropicBlockAcc::ToolUse(AnthropicToolAcc {
                                id: id.clone(),
                                name: name.clone(),
                                arguments: String::new(),
                            }),
                        );
                        if !id.is_empty() || !name.is_empty() {
                            let call_id = if id.is_empty() {
                                format!("tool_{idx}")
                            } else {
                                id
                            };
                            let f = CompactStreamFrame::ToolCallDelta {
                                call_id,
                                name: (!name.is_empty()).then_some(name),
                                delta: String::new(),
                            };
                            on_frame(f.clone());
                            self.frames.push(f);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let idx = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = payload.get("delta") else {
                    return Ok(());
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                let entry = self
                                    .blocks
                                    .entry(idx)
                                    .or_insert_with(|| AnthropicBlockAcc::Text(String::new()));
                                if let AnthropicBlockAcc::Text(buf) = entry {
                                    buf.push_str(t);
                                }
                                let f = CompactStreamFrame::TextDelta {
                                    text: t.to_string(),
                                };
                                on_frame(f.clone());
                                self.frames.push(f);
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                            if !t.is_empty() {
                                let entry = self.blocks.entry(idx).or_insert_with(|| {
                                    AnthropicBlockAcc::Thinking {
                                        text: String::new(),
                                        signature: String::new(),
                                        redacted: false,
                                    }
                                });
                                if let AnthropicBlockAcc::Thinking { text, .. } = entry {
                                    text.push_str(t);
                                }
                                let f = CompactStreamFrame::ThinkingDelta {
                                    text: t.to_string(),
                                };
                                on_frame(f.clone());
                                self.frames.push(f);
                            }
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str) {
                            if !sig.is_empty() {
                                let entry = self.blocks.entry(idx).or_insert_with(|| {
                                    AnthropicBlockAcc::Thinking {
                                        text: String::new(),
                                        signature: String::new(),
                                        redacted: false,
                                    }
                                });
                                if let AnthropicBlockAcc::Thinking { signature, .. } = entry {
                                    signature.push_str(sig);
                                }
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            if !partial.is_empty() {
                                let entry = self.blocks.entry(idx).or_insert_with(|| {
                                    AnthropicBlockAcc::ToolUse(AnthropicToolAcc::default())
                                });
                                if let AnthropicBlockAcc::ToolUse(acc) = entry {
                                    acc.arguments.push_str(partial);
                                    let call_id = if acc.id.is_empty() {
                                        format!("tool_{idx}")
                                    } else {
                                        acc.id.clone()
                                    };
                                    let f = CompactStreamFrame::ToolCallDelta {
                                        call_id,
                                        name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                                        delta: partial.to_string(),
                                    };
                                    on_frame(f.clone());
                                    self.frames.push(f);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = payload
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(match reason {
                        "end_turn" | "stop_sequence" => StopReason::EndTurn,
                        "tool_use" => StopReason::ToolUse,
                        "max_tokens" => StopReason::MaxTokens,
                        "refusal" => StopReason::Refusal,
                        _ => StopReason::EndTurn,
                    });
                }
                if let Some(u) = payload.get("usage").and_then(Value::as_object) {
                    self.apply_usage_object(u);
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        if let Some(err) = self.terminal_error {
            return Err(err);
        }
        let mut content = Vec::new();
        let mut tool_calls = Vec::new();
        for (idx, block) in self.blocks {
            match block {
                AnthropicBlockAcc::Text(text) => {
                    if !text.is_empty() {
                        content.push(ContentBlock::Text { text });
                    }
                }
                AnthropicBlockAcc::Thinking {
                    text,
                    signature,
                    redacted,
                } => {
                    if redacted {
                        if !text.is_empty() {
                            content.push(ContentBlock::Thinking {
                                text,
                                signature: None,
                                redacted: true,
                            });
                        }
                    } else if !text.is_empty() || !signature.is_empty() {
                        content.push(ContentBlock::Thinking {
                            text,
                            signature: (!signature.is_empty()).then_some(signature),
                            redacted: false,
                        });
                    }
                }
                AnthropicBlockAcc::ToolUse(acc) => {
                    tool_calls.push(ToolCallSpec {
                        call_id: if acc.id.is_empty() {
                            format!("toolu_{idx}")
                        } else {
                            acc.id
                        },
                        name: acc.name,
                        raw_arguments: if acc.arguments.trim().is_empty() {
                            "{}".to_string()
                        } else {
                            acc.arguments
                        },
                    });
                }
            }
        }

        if content.is_empty() && tool_calls.is_empty() {
            return Err(empty_response_error(provider, model));
        }

        let stop_reason = self.stop_reason.or(Some(if tool_calls.is_empty() {
            StopReason::EndTurn
        } else {
            StopReason::ToolUse
        }));

        Ok(ModelStepOutput {
            content,
            tool_calls,
            stream: self.frames,
            usage: self.saw_usage.then_some(self.usage),
            stop_reason,
        })
    }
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
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(aborted_error());
        }

        let url = self.messages_url();
        let body = self.build_messages_request_body(request);

        let (http, parsed) = ValidatedHttpClient::new(stream_policy(self.config.allow_loopback))
            .prepare_streaming_url(&url)
            .await
            .map_err(|e| CoreError::Llm(e.to_string()))?;

        let mut req_builder = http
            .post(parsed)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body);

        for (k, v) in &self.config.extra_headers {
            req_builder = req_builder.header(k, v);
        }

        let resp = req_builder
            .send()
            .await
            .map_err(|e| CoreError::Llm(format!("HTTP request failed: {e}")))?;

        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = read_error_snippet(resp).await;
            return Err(classify_http_error(status, &err_body));
        }

        let mut parser = SseParser::new();
        let mut acc = AnthropicStreamAccumulator::default();
        let mut stream = resp.bytes_stream();
        let idle_timeout = self.config.idle_timeout();

        loop {
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                return Err(aborted_error());
            }

            let next_chunk = tokio::time::timeout(idle_timeout, stream.next())
                .await
                .map_err(|_| stream_idle_timeout_error(idle_timeout.as_secs()))?;

            let Some(chunk_res) = next_chunk else {
                break;
            };
            let chunk = chunk_res.map_err(|e| CoreError::Llm(format!("stream read error: {e}")))?;

            for ev in parser.push(&chunk) {
                dispatch_anthropic_sse(&mut acc, ev, on_frame)?;
            }
        }

        for ev in parser.finish() {
            dispatch_anthropic_sse(&mut acc, ev, on_frame)?;
        }

        acc.finalize(&request.header.provider, &request.header.model)
    }
}

fn dispatch_anthropic_sse(
    acc: &mut AnthropicStreamAccumulator,
    ev: crate::sse::SseEvent,
    on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
) -> CoreResult<()> {
    let data = ev.data.trim();
    match serde_json::from_str::<Value>(data) {
        Ok(payload) => acc.apply_event(ev.event.as_deref(), &payload, on_frame),
        Err(_) if ev.event.as_deref().map(str::trim) == Some("error") => {
            Err(classify_stream_error(None, data))
        }
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
