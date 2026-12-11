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
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
    TokenUsage, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_net_guard::{read_response_json_strict, validate_url_static, ValidatedHttpClient};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{json, Value};

use crate::config::{ImageBlobResolver, LlmProviderConfig, ProviderKind};
use crate::error::{
    aborted_error, classify_http_error, empty_response_error, stream_idle_timeout_error,
};
use crate::http_guard::{probe_policy, read_error_snippet, stream_policy, LLM_MODELS_MAX_BYTES};
use crate::sse::SseParser;

pub struct OpenAiCompatibleClient {
    config: LlmProviderConfig,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
}

impl OpenAiCompatibleClient {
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

    pub fn config(&self) -> &LlmProviderConfig {
        &self.config
    }

    /// Probe `GET {base_url}/models` to verify connectivity and discover available model IDs.
    pub async fn list_models(&self) -> CoreResult<Vec<String>> {
        let base = self.config.base_url.trim_end_matches('/');
        let url = format!("{base}/models");
        let (http, parsed) = ValidatedHttpClient::new(probe_policy(self.config.allow_loopback))
            .prepare_url(&url)
            .await
            .map_err(|e| CoreError::Llm(e.to_string()))?;
        let mut req = http.get(parsed);
        if !self.config.api_key.trim().is_empty() {
            req = req.bearer_auth(&self.config.api_key);
        }
        for (k, v) in &self.config.extra_headers {
            req = req.header(k, v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Llm(format!("model probe failed: {e}")))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = read_error_snippet(resp).await;
            return Err(classify_http_error(status, &err_body));
        }
        let body: Value = read_response_json_strict(resp, LLM_MODELS_MAX_BYTES)
            .await
            .map_err(|e| CoreError::Llm(format!("invalid /models json: {e}")))?;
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

    /// Encode `DerivedModelMessage`s and `ToolDefinition`s into the Chat Completions wire body.
    pub fn build_chat_request_body(&self, req: &ModelStepRequest<'_>) -> Value {
        let model = if req.header.model.trim().is_empty() {
            self.config.default_model.clone()
        } else {
            req.header.model.clone()
        };

        let resolver = self.image_resolver.as_deref();
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| encode_openai_message(m, resolver))
            .collect();

        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        if let Some(max_tokens) = req.header.max_tokens.or(self.config.default_max_tokens) {
            body["max_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = self.config.default_temperature {
            body["temperature"] = json!(temp);
        }
        if let Some(effort) = &req.header.reasoning_effort {
            if !effort.trim().is_empty() {
                body["reasoning_effort"] = json!(effort);
            }
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req.tools.iter().map(encode_openai_tool).collect::<Vec<_>>());
            body["parallel_tool_calls"] = json!(true);
        }
        body
    }

    fn endpoint_url(&self) -> String {
        let base = self.config.base_url.trim().trim_end_matches('/');
        match self.config.kind {
            ProviderKind::OpenAiResponses => {
                if base.ends_with("/responses") {
                    base.to_string()
                } else {
                    format!("{base}/responses")
                }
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

fn encode_openai_tool(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.input_schema,
        }
    })
}

fn encode_openai_message(
    msg: &DerivedModelMessage,
    image_resolver: Option<&dyn ImageBlobResolver>,
) -> Value {
    let role = match msg.role {
        DerivedRole::System => "system",
        DerivedRole::User => "user",
        DerivedRole::Assistant => "assistant",
        DerivedRole::Tool => "tool",
    };

    let has_images = msg.content.iter().any(|b| {
        matches!(
            b,
            ContentBlock::ImageRef {
                offloaded: false,
                ..
            }
        )
    });

    let content_val = if has_images {
        let parts: Vec<Value> = msg
            .content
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
                    } else if media_id.starts_with("http://")
                        || media_id.starts_with("https://")
                        || media_id.starts_with("data:")
                    {
                        json!({ "type": "image_url", "image_url": { "url": media_id } })
                    } else if let Some((resolved_mime, b64)) =
                        image_resolver.and_then(|r| r.resolve_image_base64(media_id).ok().flatten())
                    {
                        json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{resolved_mime};base64,{b64}") }
                        })
                    } else {
                        json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime_type};base64,{media_id}") }
                        })
                    }
                }
            })
            .collect();
        Value::Array(parts)
    } else {
        let joined = msg
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } => text.clone(),
                ContentBlock::SpillPreview {
                    spill_id, preview, ..
                } => format!("[spill:{spill_id}]\n{preview}"),
                ContentBlock::ImageRef { .. } => "[Earlier image omitted]".to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        Value::String(joined)
    };

    let mut obj = json!({
        "role": role,
        "content": content_val,
    });

    if let Some(call_id) = &msg.call_id {
        obj["tool_call_id"] = json!(call_id);
    }

    if !msg.tool_calls.is_empty() {
        obj["tool_calls"] = json!(msg
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.call_id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.raw_arguments,
                    }
                })
            })
            .collect::<Vec<_>>());
    }

    obj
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
}

impl OpenAiStreamAccumulator {
    pub fn apply_chunk(
        &mut self,
        payload: &Value,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) {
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

        let Some(choices) = payload.get("choices").and_then(Value::as_array) else {
            return;
        };
        let Some(choice) = choices.first() else {
            return;
        };

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop_reason = Some(match reason {
                "stop" => StopReason::EndTurn,
                "tool_calls" | "function_call" => StopReason::ToolUse,
                "length" => StopReason::MaxTokens,
                "content_filter" => StopReason::Refusal,
                _ => StopReason::EndTurn,
            });
        }

        let Some(delta) = choice.get("delta") else {
            return;
        };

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
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        let tool_calls: Vec<ToolCallSpec> = self
            .tool_calls
            .into_iter()
            .map(|(idx, acc)| ToolCallSpec {
                call_id: if acc.id.is_empty() {
                    format!("call_{idx}")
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
            usage: self.usage,
            stop_reason,
        })
    }
}

#[async_trait]
impl SurfaceModelPort for OpenAiCompatibleClient {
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

        let url = self.endpoint_url();
        let body = self.build_chat_request_body(request);

        let (http, parsed) = ValidatedHttpClient::new(stream_policy(self.config.allow_loopback))
            .prepare_streaming_url(&url)
            .await
            .map_err(|e| CoreError::Llm(e.to_string()))?;

        let mut req_builder = http.post(parsed).json(&body);
        if !self.config.api_key.trim().is_empty() {
            req_builder = req_builder.bearer_auth(&self.config.api_key);
        }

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
        let mut acc = OpenAiStreamAccumulator::default();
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
                if ev.data.trim() == "[DONE]" {
                    return acc.finalize(&request.header.provider, &request.header.model);
                }
                if let Ok(payload) = serde_json::from_str::<Value>(&ev.data) {
                    acc.apply_chunk(&payload, on_frame);
                }
            }
        }

        for ev in parser.finish() {
            if ev.data.trim() != "[DONE]" {
                if let Ok(payload) = serde_json::from_str::<Value>(&ev.data) {
                    acc.apply_chunk(&payload, on_frame);
                }
            }
        }

        acc.finalize(&request.header.provider, &request.header.model)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct StaticBlobResolver;
    impl ImageBlobResolver for StaticBlobResolver {
        fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
            if media_id == "att-local-1" {
                Ok(Some(("image/png".into(), "iVBORw0KGgo=".into())))
            } else {
                Ok(None)
            }
        }
    }

    #[test]
    fn openai_hydrates_local_image_blob_and_supports_ollama_config() {
        let cfg = LlmProviderConfig::ollama(Some("http://127.0.0.1:11434/v1"), "qwen2.5-vl")
            .with_allow_loopback(true);
        assert!(cfg.api_key.is_empty());
        let client = OpenAiCompatibleClient::new(cfg)
            .unwrap()
            .with_image_resolver(Arc::new(StaticBlobResolver));
        let header = EpochHeader {
            provider: "ollama".into(),
            model: "qwen2.5-vl".into(),
            reasoning_effort: None,
            max_tokens: Some(1024),
            tool_names: vec![],
        };
        let messages = vec![DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![
                ContentBlock::Text {
                    text: "Describe screenshot".into(),
                },
                ContentBlock::ImageRef {
                    media_id: "att-local-1".into(),
                    mime_type: "image/png".into(),
                    offloaded: false,
                },
                ContentBlock::ImageRef {
                    media_id: "att-old".into(),
                    mime_type: "image/png".into(),
                    offloaded: true,
                },
            ],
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
        let body = client.build_chat_request_body(&req);
        assert_eq!(body["model"], "qwen2.5-vl");
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );
        assert_eq!(
            body["messages"][0]["content"][2]["text"],
            "[Earlier image omitted]"
        );
    }

    #[test]
    fn openai_accumulator_merges_parallel_tool_calls_thinking_and_usage() {
        let mut acc = OpenAiStreamAccumulator::default();
        let seen = Mutex::new(Vec::new());
        let cb = |frame: CompactStreamFrame| seen.lock().unwrap().push(frame);

        acc.apply_chunk(
            &json!({"choices":[{"delta":{"reasoning_content":"plan"}}]}),
            &cb,
        );
        acc.apply_chunk(
            &json!({"choices":[{"delta":{"content":"Checking files."}}]}),
            &cb,
        );
        acc.apply_chunk(
            &json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"c1","function":{"name":"read","arguments":"{\"path\":"}},
                {"index":1,"id":"c2","function":{"name":"grep","arguments":"{\"pattern\":\"foo\"}"}}
            ]}}]}),
            &cb,
        );
        acc.apply_chunk(
            &json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"\"a.rs\"}"}}
            ]},"finish_reason":"tool_calls"}]}),
            &cb,
        );
        acc.apply_chunk(
            &json!({"choices":[],"usage":{"prompt_tokens":120,"completion_tokens":45,"prompt_tokens_details":{"cached_tokens":90}}}),
            &cb,
        );

        let out = acc.finalize("openai", "gpt-4o").unwrap();
        assert_eq!(out.tool_calls.len(), 2);
        assert_eq!(out.tool_calls[0].call_id, "c1");
        assert_eq!(out.tool_calls[0].name, "read");
        assert_eq!(out.tool_calls[0].raw_arguments, "{\"path\":\"a.rs\"}");
        assert_eq!(out.tool_calls[1].call_id, "c2");
        assert_eq!(out.stop_reason, Some(StopReason::ToolUse));
        let usage = out.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 45);
        assert_eq!(usage.cached_tokens, 90);
        assert!(seen.lock().unwrap().len() >= 5);
    }

    #[test]
    fn openai_accumulator_emits_tool_name_before_and_with_argument_deltas() {
        let mut acc = OpenAiStreamAccumulator::default();
        let seen = Mutex::new(Vec::new());
        let cb = |frame: CompactStreamFrame| seen.lock().unwrap().push(frame);

        acc.apply_chunk(
            &json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_read_1","function":{"name":"read","arguments":""}}
            ]}}]}),
            &cb,
        );
        acc.apply_chunk(
            &json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"{\"path\":\"Cargo.toml\"}"}}
            ]},"finish_reason":"tool_calls"}]}),
            &cb,
        );

        let frames = seen.lock().unwrap().clone();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames[0],
            CompactStreamFrame::ToolCallDelta {
                call_id: "call_read_1".into(),
                name: Some("read".into()),
                delta: String::new(),
            }
        );
        assert_eq!(
            frames[1],
            CompactStreamFrame::ToolCallDelta {
                call_id: "call_read_1".into(),
                name: Some("read".into()),
                delta: "{\"path\":\"Cargo.toml\"}".into(),
            }
        );
    }

    #[test]
    fn openai_client_enforces_ssrf_policy_and_loopback_toggle() {
        for blocked in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:11434/v1",
            "http://169.254.169.254/v1",
            "http://10.0.0.1/v1",
            "http://100.64.0.1/v1",
            "http://[::ffff:169.254.169.254]/v1",
        ] {
            let cfg = LlmProviderConfig::openai_compatible(blocked, "k", "m");
            let err = OpenAiCompatibleClient::new(cfg).err().unwrap().to_string();
            assert!(
                err.contains("SSRF_DENIED"),
                "expected SSRF_DENIED for {blocked}, got {err}"
            );
        }

        let loopback_ok = LlmProviderConfig::ollama(Some("http://127.0.0.1:11434/v1"), "llama3.2")
            .with_allow_loopback(true);
        assert!(OpenAiCompatibleClient::new(loopback_ok).is_ok());

        let metadata_still_blocked =
            LlmProviderConfig::openai_compatible("http://169.254.169.254/v1", "k", "m")
                .with_allow_loopback(true);
        let err = OpenAiCompatibleClient::new(metadata_still_blocked)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("SSRF_DENIED"));
    }
}
