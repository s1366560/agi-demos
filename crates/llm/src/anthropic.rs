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
use std::time::Duration;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole,
    EpochHeader, StopReason, TokenUsage, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Value};

use crate::config::{ImageBlobResolver, LlmProviderConfig, DEFAULT_CONNECT_TIMEOUT_SECS};
use crate::error::{
    aborted_error, classify_http_error, empty_response_error, stream_idle_timeout_error,
};
use crate::sse::SseParser;

const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicClient {
    http: reqwest::Client,
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl AnthropicClient {
    pub fn new(config: LlmProviderConfig) -> CoreResult<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
            .build()
            .map_err(|e| CoreError::Llm(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            http,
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
        let mut req = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(8))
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
            let err_body = resp.text().await.unwrap_or_default();
            return Err(classify_http_error(status, &err_body));
        }
        let body: Value = resp
            .json()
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
                    let blocks = encode_anthropic_blocks(&msg.content, resolver);
                    append_merged_message(&mut messages, "user", blocks);
                }
                DerivedRole::Assistant => {
                    let mut blocks = encode_anthropic_blocks(&msg.content, resolver);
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
                    let content = encode_anthropic_blocks(&msg.content, resolver);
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
    }
}

fn encode_anthropic_blocks(
    blocks: &[ContentBlock],
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> Vec<Value> {
    blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => json!({ "type": "text", "text": text }),
            ContentBlock::SpillPreview {
                spill_id, preview, ..
            } => json!({
                "type": "text",
                "text": format!("[spill:{spill_id}]\n{preview}")
            }),
            ContentBlock::ImageRef {
                media_id,
                mime_type,
                offloaded,
            } => {
                if *offloaded {
                    json!({ "type": "text", "text": "[Earlier image omitted]" })
                } else if let Some((resolved_mime, b64)) =
                    image_resolver.and_then(|r| r.resolve_image_base64(media_id).ok().flatten())
                {
                    json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": resolved_mime,
                            "data": b64,
                        }
                    })
                } else {
                    json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": media_id,
                        }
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

#[derive(Default)]
pub struct AnthropicStreamAccumulator {
    text: String,
    thinking: String,
    tools: BTreeMap<usize, AnthropicToolAcc>,
    frames: Vec<CompactStreamFrame>,
    usage: TokenUsage,
    saw_usage: bool,
    stop_reason: Option<StopReason>,
}

impl AnthropicStreamAccumulator {
    pub fn apply_event(
        &mut self,
        event_type: Option<&str>,
        payload: &Value,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) {
        let kind = event_type
            .or_else(|| payload.get("type").and_then(Value::as_str))
            .unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(u) = payload
                    .get("message")
                    .and_then(|m| m.get("usage"))
                    .and_then(Value::as_object)
                {
                    self.saw_usage = true;
                    self.usage.prompt_tokens = u
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.prompt_tokens);
                    self.usage.cached_tokens = u
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cached_tokens);
                    self.usage.cache_write_tokens = u
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.cache_write_tokens);
                }
            }
            "content_block_start" => {
                let idx = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(cb) = payload.get("content_block") {
                    if cb.get("type").and_then(Value::as_str) == Some("tool_use") {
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
                        self.tools.insert(
                            idx,
                            AnthropicToolAcc {
                                id: id.clone(),
                                name: name.clone(),
                                arguments: String::new(),
                            },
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
                }
            }
            "content_block_delta" => {
                let idx = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = payload.get("delta") else {
                    return;
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                self.text.push_str(t);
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
                                self.thinking.push_str(t);
                                let f = CompactStreamFrame::ThinkingDelta {
                                    text: t.to_string(),
                                };
                                on_frame(f.clone());
                                self.frames.push(f);
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            if !partial.is_empty() {
                                let acc = self.tools.entry(idx).or_default();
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
                if let Some(out_tokens) = payload
                    .get("usage")
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(Value::as_u64)
                {
                    self.saw_usage = true;
                    self.usage.completion_tokens = out_tokens;
                }
            }
            _ => {}
        }
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        let tool_calls: Vec<ToolCallSpec> = self
            .tools
            .into_iter()
            .map(|(idx, acc)| ToolCallSpec {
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
            })
            .collect();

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

        let mut req_builder = self
            .http
            .post(&url)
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
            let err_body = resp.text().await.unwrap_or_default();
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
                if let Ok(payload) = serde_json::from_str::<Value>(&ev.data) {
                    acc.apply_event(ev.event.as_deref(), &payload, on_frame);
                }
            }
        }

        for ev in parser.finish() {
            if let Ok(payload) = serde_json::from_str::<Value>(&ev.data) {
                acc.apply_event(ev.event.as_deref(), &payload, on_frame);
            }
        }

        acc.finalize(&request.header.provider, &request.header.model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::tool_definition::ToolDefinition;

    #[test]
    fn anthropic_request_applies_cache_control_breakpoints() {
        let client =
            AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-3-7-sonnet")).unwrap();
        let header = EpochHeader {
            provider: "anthropic".into(),
            model: "claude-3-7-sonnet".into(),
            reasoning_effort: None,
            max_tokens: Some(4096),
            tool_names: vec!["read".into()],
        };
        let messages = vec![
            DerivedModelMessage {
                seq: 0,
                role: DerivedRole::System,
                content: vec![ContentBlock::Text {
                    text: "static system".into(),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
            DerivedModelMessage {
                seq: 1,
                role: DerivedRole::User,
                content: vec![ContentBlock::Text {
                    text: "hello".into(),
                }],
                tool_calls: vec![],
                call_id: None,
                is_error: false,
            },
        ];
        let tools = vec![ToolDefinition::new(
            "read",
            "Read file",
            json!({"type":"object"}),
        )];
        let req = ModelStepRequest {
            header: &header,
            messages: &messages,
            tools: &tools,
            cache_hints: vec![
                CacheControlHint::SystemPrefix,
                CacheControlHint::ToolDefinitions,
                CacheControlHint::LastUserTurn,
            ],
            turn: 1,
            step: 1,
        };
        let body = client.build_messages_request_body(&req);
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn anthropic_accumulator_parses_cache_usage_thinking_and_tool_use() {
        let mut acc = AnthropicStreamAccumulator::default();
        let frames = std::sync::Mutex::new(Vec::new());
        let cb = |f: CompactStreamFrame| frames.lock().unwrap().push(f);
        acc.apply_event(
            Some("message_start"),
            &json!({"message":{"usage":{"input_tokens":50,"cache_read_input_tokens":1000,"cache_creation_input_tokens":200}}}),
            &cb,
        );
        acc.apply_event(
            Some("content_block_start"),
            &json!({"index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read"}}),
            &cb,
        );
        acc.apply_event(
            Some("content_block_delta"),
            &json!({"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"x\"}"}}),
            &cb,
        );
        acc.apply_event(
            Some("message_delta"),
            &json!({"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":33}}),
            &cb,
        );

        let emitted = frames.lock().unwrap().clone();
        assert_eq!(
            emitted[0],
            CompactStreamFrame::ToolCallDelta {
                call_id: "toolu_1".into(),
                name: Some("read".into()),
                delta: String::new(),
            }
        );
        assert_eq!(
            emitted[1],
            CompactStreamFrame::ToolCallDelta {
                call_id: "toolu_1".into(),
                name: Some("read".into()),
                delta: "{\"path\":\"x\"}".into(),
            }
        );

        let out = acc.finalize("anthropic", "claude").unwrap();
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(out.tool_calls[0].call_id, "toolu_1");
        assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
        let u = out.usage.unwrap();
        assert_eq!(u.prompt_tokens, 50);
        assert_eq!(u.completion_tokens, 33);
        assert_eq!(u.cached_tokens, 1000);
        assert_eq!(u.cache_write_tokens, 200);
    }

    struct MockAnthropicBlobResolver;
    impl ImageBlobResolver for MockAnthropicBlobResolver {
        fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
            if media_id == "att-shot-7" {
                Ok(Some(("image/webp".into(), "UklGRg==".into())))
            } else {
                Ok(None)
            }
        }
    }

    #[test]
    fn anthropic_hydrates_local_image_blob_base64() {
        let client = AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-sonnet-4"))
            .unwrap()
            .with_image_resolver(Arc::new(MockAnthropicBlobResolver));
        let header = EpochHeader {
            provider: "anthropic".into(),
            model: "claude-sonnet-4".into(),
            reasoning_effort: None,
            max_tokens: Some(1024),
            tool_names: vec![],
        };
        let messages = vec![DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![ContentBlock::ImageRef {
                media_id: "att-shot-7".into(),
                mime_type: "image/png".into(),
                offloaded: false,
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        }];
        let req = ModelStepRequest {
            header: &header,
            messages: &messages,
            tools: &[],
            cache_hints: vec![],
            turn: 1,
            step: 1,
        };
        let body = client.build_messages_request_body(&req);
        assert_eq!(
            body["messages"][0]["content"][0]["source"]["media_type"],
            "image/webp"
        );
        assert_eq!(
            body["messages"][0]["content"][0]["source"]["data"],
            "UklGRg=="
        );
    }

    #[test]
    fn resolves_messages_and_models_urls_without_duplicate_v1() {
        let std_client =
            AnthropicClient::new(LlmProviderConfig::anthropic("k", "claude-sonnet-4-6")).unwrap();
        assert_eq!(
            std_client.messages_url(),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            std_client.models_url(),
            "https://api.anthropic.com/v1/models"
        );

        let minimax_client = AnthropicClient::new(
            LlmProviderConfig::anthropic("k", "MiniMax-M2.5")
                .with_base_url(Some("https://api.minimax.io/anthropic/v1")),
        )
        .unwrap();
        assert_eq!(
            minimax_client.messages_url(),
            "https://api.minimax.io/anthropic/v1/messages"
        );
        assert_eq!(
            minimax_client.models_url(),
            "https://api.minimax.io/anthropic/v1/models"
        );
    }
}
