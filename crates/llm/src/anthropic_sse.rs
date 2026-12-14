//! Anthropic Messages SSE accumulator and event dispatcher.

use std::collections::BTreeMap;

use agistack_core::agent::loop_driver::ModelStepOutput;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, StopReason, TokenUsage, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use serde_json::Value;

use crate::error::{classify_stream_error, empty_response_error};
use crate::error::{stream_error, LlmErrorCode};

#[derive(Default)]
struct AnthropicToolAcc {
    id: String,
    name: String,
    arguments: String,
    input: Option<Value>,
    closed: bool,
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
    stopped: bool,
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
        let kind = event_name
            .filter(|name| *name != "message")
            .or(payload_type)
            .unwrap_or("");
        if event_name == Some("error")
            || payload_type == Some("error")
            || !payload["error"].is_null()
        {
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
        if self.stopped
            || event_name.is_some_and(|name| {
                name != "message" && payload_type.is_some_and(|kind| kind != name)
            })
        {
            return Err(stream_error(LlmErrorCode::InvalidStream));
        }
        match kind {
            "message_stop" => self.stopped = true,
            "content_block_stop" => {
                let idx = payload.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(AnthropicBlockAcc::ToolUse(acc)) = self.blocks.get_mut(&idx) {
                    acc.closed = true;
                }
            }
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
                                input: cb.get("input").cloned(),
                                closed: false,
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
                        let Some(AnthropicBlockAcc::ToolUse(acc)) = self.blocks.get_mut(&idx)
                        else {
                            return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                        };
                        let partial = delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .ok_or_else(|| stream_error(LlmErrorCode::IncompleteToolCall))?;
                        if acc.closed {
                            return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                        }
                        if !partial.is_empty() {
                            acc.arguments.push_str(partial);
                            let frame = CompactStreamFrame::ToolCallDelta {
                                call_id: acc.id.clone(),
                                name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                                delta: partial.to_string(),
                            };
                            on_frame(frame.clone());
                            self.frames.push(frame);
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
                        _ => return Err(stream_error(LlmErrorCode::InvalidStream)),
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

    pub(super) fn terminal(&self) -> bool {
        self.stopped
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        if let Some(err) = self.terminal_error {
            return Err(err);
        }
        if !self.stopped {
            return Err(stream_error(LlmErrorCode::Interrupted));
        }
        let mut content = Vec::new();
        let mut tool_calls = Vec::new();
        for block in self.blocks.into_values() {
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
                    if !acc.closed {
                        return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                    }
                    tool_calls.push(ToolCallSpec {
                        call_id: acc.id,
                        name: acc.name,
                        raw_arguments: if acc.arguments.is_empty() {
                            acc.input.map(|input| input.to_string()).unwrap_or_default()
                        } else {
                            acc.arguments
                        },
                    });
                }
            }
        }
        // Some compatible servers send message_stop without a message_delta
        // for text. Tools always require an explicit tool_use reason.
        let reason = self.stop_reason.unwrap_or(StopReason::EndTurn);
        crate::stream::validate_calls(reason, &tool_calls)?;
        if content.is_empty() && tool_calls.is_empty() && reason == StopReason::EndTurn {
            return Err(empty_response_error(provider, model));
        }
        let stop_reason = Some(reason);
        Ok(ModelStepOutput {
            content,
            tool_calls,
            stream: self.frames,
            usage: self.saw_usage.then_some(self.usage),
            stop_reason,
            resolved_route: None,
        })
    }
}
