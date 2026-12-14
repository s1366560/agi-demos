//! Native SSE event accumulator for the OpenAI Responses API (`POST /responses`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use agistack_core::agent::loop_driver::ModelStepOutput;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, StopReason, TokenUsage, ToolCallSpec,
};
use agistack_core::ports::{CoreError, CoreResult};
use serde_json::Value;

use crate::error::{classify_stream_error, empty_response_error, stream_error, LlmErrorCode};

#[derive(Default)]
struct ResponsesToolCallAcc {
    item_id: String,
    call_id: String,
    name: String,
    arguments: String,
    received_arg_delta: bool,
}

#[derive(Default)]
pub struct OpenAiResponsesAccumulator {
    text: String,
    thinking: String,
    saw_text_delta: bool,
    saw_text_done: bool,
    saw_text_item_done: bool,
    saw_thinking_delta: bool,
    saw_thinking_done: bool,
    saw_thinking_item_done: bool,
    saw_refusal: bool,
    tool_calls: BTreeMap<usize, ResponsesToolCallAcc>,
    item_id_to_index: HashMap<String, usize>,
    call_id_to_index: HashMap<String, usize>,
    next_synthetic_index: usize,
    frames: Vec<CompactStreamFrame>,
    usage: Option<TokenUsage>,
    stop_reason: Option<StopReason>,
    terminal_error: Option<String>,
}

impl OpenAiResponsesAccumulator {
    fn emit(
        &mut self,
        frame: CompactStreamFrame,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) {
        on_frame(frame.clone());
        self.frames.push(frame);
    }

    fn resolve_tool_index(
        &mut self,
        item_id: Option<&str>,
        call_id: Option<&str>,
        output_index: Option<usize>,
    ) -> usize {
        let idx = item_id
            .and_then(|id| self.item_id_to_index.get(id).copied())
            .or_else(|| call_id.and_then(|id| self.call_id_to_index.get(id).copied()))
            .or(output_index)
            .unwrap_or_else(|| {
                let next = self.next_synthetic_index;
                self.next_synthetic_index = next.saturating_add(1);
                next
            });
        if idx >= self.next_synthetic_index {
            self.next_synthetic_index = idx.saturating_add(1);
        }
        if let Some(id) = item_id {
            self.item_id_to_index.insert(id.to_string(), idx);
        }
        if let Some(id) = call_id {
            self.call_id_to_index.insert(id.to_string(), idx);
        }
        idx
    }

    fn fail_stream(&mut self, code: Option<&str>, message: &str) -> CoreError {
        let err = classify_stream_error(code, message);
        let msg = match &err {
            CoreError::Llm(s) => s.clone(),
            other => other.to_string(),
        };
        self.terminal_error = Some(msg);
        err
    }

    fn extract_and_fail(&mut self, payload: &Value) -> CoreError {
        let err_obj = payload
            .get("response")
            .and_then(|r| r.get("error"))
            .filter(|v| !v.is_null())
            .or_else(|| payload.get("error").filter(|v| !v.is_null()))
            .unwrap_or(payload);
        let code = err_obj
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| err_obj.get("type").and_then(Value::as_str));
        let message = err_obj
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err_obj.as_str())
            .unwrap_or("responses stream failed");
        self.fail_stream(code, message)
    }

    fn ingest_completed_item(
        &mut self,
        item: &Value,
        output_index: Option<usize>,
        from_response_completed: bool,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) -> (bool, bool) {
        let mut ingested_text = false;
        let mut ingested_thinking = false;
        match item.get("type").and_then(Value::as_str).unwrap_or("") {
            "function_call" => {
                let item_id = non_empty_str(item.get("id"));
                let call_id = non_empty_str(item.get("call_id"));
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                let args = item.get("arguments").and_then(Value::as_str).unwrap_or("");
                let idx = self.resolve_tool_index(item_id, call_id, output_index);
                let mut frame_to_emit = None;
                {
                    let acc = self.tool_calls.entry(idx).or_default();
                    if let Some(id) = item_id {
                        acc.item_id = id.to_string();
                    }
                    if let Some(id) = call_id {
                        acc.call_id = id.to_string();
                    }
                    if !name.is_empty() {
                        acc.name = name.to_string();
                    }
                    if !args.is_empty() {
                        if !acc.received_arg_delta {
                            acc.arguments = args.to_string();
                            acc.received_arg_delta = true;
                            frame_to_emit = Some(CompactStreamFrame::ToolCallDelta {
                                call_id: effective_call_id(acc, idx),
                                name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                                delta: args.to_string(),
                            });
                        } else {
                            acc.arguments = args.to_string();
                        }
                    }
                }
                if let Some(frame) = frame_to_emit {
                    self.emit(frame, on_frame);
                }
            }
            "message"
                if !self.saw_text_delta
                    && !self.saw_text_done
                    && (!from_response_completed || !self.saw_text_item_done) =>
            {
                if let Some(parts) = item.get("content").and_then(Value::as_array) {
                    for part in parts {
                        let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                        match ptype {
                            "output_text" | "text" => {
                                if let Some(t) = non_empty_str(part.get("text")) {
                                    self.text.push_str(t);
                                    self.emit(
                                        CompactStreamFrame::TextDelta {
                                            text: t.to_string(),
                                        },
                                        on_frame,
                                    );
                                    ingested_text = true;
                                }
                            }
                            "refusal" => {
                                self.saw_refusal = true;
                                if let Some(r) = non_empty_str(part.get("refusal"))
                                    .or_else(|| non_empty_str(part.get("text")))
                                {
                                    self.text.push_str(r);
                                    self.emit(
                                        CompactStreamFrame::TextDelta {
                                            text: r.to_string(),
                                        },
                                        on_frame,
                                    );
                                    ingested_text = true;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if ingested_text && !from_response_completed {
                    self.saw_text_item_done = true;
                }
            }
            "reasoning"
                if !self.saw_thinking_delta
                    && !self.saw_thinking_done
                    && (!from_response_completed || !self.saw_thinking_item_done) =>
            {
                for key in ["summary", "content"] {
                    if let Some(parts) = item.get(key).and_then(Value::as_array) {
                        for part in parts {
                            let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                            if matches!(ptype, "summary_text" | "reasoning_text" | "text" | "") {
                                if let Some(t) = non_empty_str(part.get("text")) {
                                    self.thinking.push_str(t);
                                    self.emit(
                                        CompactStreamFrame::ThinkingDelta {
                                            text: t.to_string(),
                                        },
                                        on_frame,
                                    );
                                    ingested_thinking = true;
                                }
                            }
                        }
                    }
                }
                if ingested_thinking && !from_response_completed {
                    self.saw_thinking_item_done = true;
                }
            }
            _ => {}
        }
        (ingested_text, ingested_thinking)
    }

    pub fn apply_event(
        &mut self,
        event_type: Option<&str>,
        payload: &Value,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
    ) -> CoreResult<()> {
        if event_type.map(str::trim) == Some("error") {
            return Err(self.extract_and_fail(payload));
        }

        let kind = payload
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| event_type.map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("");

        if self.terminal()
            || (kind == "response.incomplete" && payload["response"]["status"] == "completed")
        {
            return Err(stream_error(LlmErrorCode::InvalidStream));
        }
        if payload["error"] != Value::Null || payload["response"]["error"] != Value::Null {
            return Err(self.extract_and_fail(payload));
        }
        match kind {
            "response.cancelled" => return Err(stream_error(LlmErrorCode::Interrupted)),
            "response.output_text.delta" => {
                if let Some(delta) = non_empty_str(payload.get("delta")) {
                    self.saw_text_delta = true;
                    self.text.push_str(delta);
                    self.emit(
                        CompactStreamFrame::TextDelta {
                            text: delta.to_string(),
                        },
                        on_frame,
                    );
                }
            }
            "response.output_text.done" => {
                if !self.saw_text_delta {
                    if let Some(text) = non_empty_str(payload.get("text")) {
                        self.text.push_str(text);
                        self.emit(
                            CompactStreamFrame::TextDelta {
                                text: text.to_string(),
                            },
                            on_frame,
                        );
                        self.saw_text_done = true;
                    }
                }
            }
            "response.refusal.delta" => {
                if let Some(delta) = non_empty_str(payload.get("delta")) {
                    self.saw_refusal = true;
                    self.saw_text_delta = true;
                    self.text.push_str(delta);
                    self.emit(
                        CompactStreamFrame::TextDelta {
                            text: delta.to_string(),
                        },
                        on_frame,
                    );
                }
            }
            "response.refusal.done" => {
                self.saw_refusal = true;
                if !self.saw_text_delta {
                    if let Some(text) = non_empty_str(payload.get("refusal"))
                        .or_else(|| non_empty_str(payload.get("text")))
                    {
                        self.text.push_str(text);
                        self.emit(
                            CompactStreamFrame::TextDelta {
                                text: text.to_string(),
                            },
                            on_frame,
                        );
                        self.saw_text_done = true;
                    }
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.delta" => {
                let delta = payload.get("delta").and_then(|d| {
                    d.as_str()
                        .or_else(|| d.get("text").and_then(Value::as_str))
                        .filter(|s| !s.is_empty())
                });
                if let Some(text) = delta {
                    self.saw_thinking_delta = true;
                    self.thinking.push_str(text);
                    self.emit(
                        CompactStreamFrame::ThinkingDelta {
                            text: text.to_string(),
                        },
                        on_frame,
                    );
                }
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                if !self.saw_thinking_delta {
                    if let Some(text) = non_empty_str(payload.get("text")) {
                        self.thinking.push_str(text);
                        self.emit(
                            CompactStreamFrame::ThinkingDelta {
                                text: text.to_string(),
                            },
                            on_frame,
                        );
                        self.saw_thinking_done = true;
                    }
                }
            }
            "response.output_item.added" => {
                let Some(item) = payload.get("item") else {
                    return Ok(());
                };
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let output_index = parse_output_index(payload);
                    let item_id = non_empty_str(item.get("id"));
                    let call_id = non_empty_str(item.get("call_id"));
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let initial_args = item.get("arguments").and_then(Value::as_str).unwrap_or("");
                    let idx = self.resolve_tool_index(item_id, call_id, output_index);
                    let mut frame_to_emit = None;
                    {
                        let acc = self.tool_calls.entry(idx).or_default();
                        if let Some(id) = item_id {
                            acc.item_id = id.to_string();
                        }
                        if let Some(id) = call_id {
                            acc.call_id = id.to_string();
                        }
                        if !name.is_empty() {
                            acc.name = name.to_string();
                        }
                        if !initial_args.is_empty() {
                            acc.arguments.push_str(initial_args);
                            acc.received_arg_delta = true;
                        }
                        if !acc.name.is_empty() || !initial_args.is_empty() {
                            frame_to_emit = Some(CompactStreamFrame::ToolCallDelta {
                                call_id: effective_call_id(acc, idx),
                                name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                                delta: initial_args.to_string(),
                            });
                        }
                    }
                    if let Some(frame) = frame_to_emit {
                        self.emit(frame, on_frame);
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let output_index = parse_output_index(payload);
                let item_id = non_empty_str(payload.get("item_id"));
                let call_id = non_empty_str(payload.get("call_id"));
                let delta = payload.get("delta").and_then(Value::as_str).unwrap_or("");
                let idx = self.resolve_tool_index(item_id, call_id, output_index);
                let mut frame_to_emit = None;
                {
                    let acc = self.tool_calls.entry(idx).or_default();
                    if let Some(id) = item_id {
                        acc.item_id = id.to_string();
                    }
                    if let Some(id) = call_id {
                        acc.call_id = id.to_string();
                    }
                    if !delta.is_empty() {
                        acc.arguments.push_str(delta);
                        acc.received_arg_delta = true;
                        frame_to_emit = Some(CompactStreamFrame::ToolCallDelta {
                            call_id: effective_call_id(acc, idx),
                            name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                            delta: delta.to_string(),
                        });
                    }
                }
                if let Some(frame) = frame_to_emit {
                    self.emit(frame, on_frame);
                }
            }
            "response.function_call_arguments.done" => {
                let output_index = parse_output_index(payload);
                let item_id = non_empty_str(payload.get("item_id"));
                let call_id = non_empty_str(payload.get("call_id"));
                let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
                let full_args = payload
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let idx = self.resolve_tool_index(item_id, call_id, output_index);
                let mut frame_to_emit = None;
                {
                    let acc = self.tool_calls.entry(idx).or_default();
                    if let Some(id) = item_id {
                        acc.item_id = id.to_string();
                    }
                    if let Some(id) = call_id {
                        acc.call_id = id.to_string();
                    }
                    if !name.is_empty() && acc.name.is_empty() {
                        acc.name = name.to_string();
                    }
                    if !full_args.is_empty() {
                        if !acc.received_arg_delta {
                            acc.arguments = full_args.to_string();
                            acc.received_arg_delta = true;
                            frame_to_emit = Some(CompactStreamFrame::ToolCallDelta {
                                call_id: effective_call_id(acc, idx),
                                name: (!acc.name.is_empty()).then(|| acc.name.clone()),
                                delta: full_args.to_string(),
                            });
                        } else {
                            acc.arguments = full_args.to_string();
                        }
                    }
                }
                if let Some(frame) = frame_to_emit {
                    self.emit(frame, on_frame);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = payload.get("item") {
                    if item["type"] == "function_call"
                        && item.get("status").is_some_and(|s| s != "completed")
                    {
                        return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                    }
                    self.ingest_completed_item(item, parse_output_index(payload), false, on_frame);
                }
            }
            "response.completed" | "response.incomplete" => {
                let resp = payload.get("response").unwrap_or(payload);
                if resp.get("output").is_some_and(|v| !v.is_array()) {
                    return Err(stream_error(LlmErrorCode::InvalidStream));
                }
                if let Some(outputs) = resp.get("output").and_then(Value::as_array) {
                    let mut ingested_text = false;
                    let mut ingested_thinking = false;
                    for (idx, item) in outputs.iter().enumerate() {
                        let (t, th) = self.ingest_completed_item(item, Some(idx), true, on_frame);
                        ingested_text |= t;
                        ingested_thinking |= th;
                    }
                    if ingested_text {
                        self.saw_text_item_done = true;
                    }
                    if ingested_thinking {
                        self.saw_thinking_item_done = true;
                    }
                }
                if let Some(u) = resp.get("usage").and_then(Value::as_object) {
                    let prompt_tokens = u
                        .get("input_tokens")
                        .or_else(|| u.get("prompt_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let completion_tokens = u
                        .get("output_tokens")
                        .or_else(|| u.get("completion_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cached_tokens = u
                        .get("input_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .or_else(|| {
                            u.get("prompt_tokens_details")
                                .and_then(|d| d.get("cached_tokens"))
                        })
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    self.usage = Some(TokenUsage {
                        prompt_tokens,
                        completion_tokens,
                        cached_tokens,
                        cache_write_tokens: 0,
                    });
                }
                let status = resp.get("status").and_then(Value::as_str).unwrap_or(
                    if kind == "response.incomplete" {
                        "incomplete"
                    } else {
                        "completed"
                    },
                );
                match status {
                    "failed" => return Err(self.extract_and_fail(payload)),
                    "cancelled" => return Err(stream_error(LlmErrorCode::Interrupted)),
                    "incomplete" => {
                        let reason = resp
                            .get("incomplete_details")
                            .and_then(|d| d.get("reason"))
                            .and_then(Value::as_str);
                        self.stop_reason = Some(match reason {
                            Some("content_filter") => StopReason::Refusal,
                            Some("max_output_tokens") => StopReason::MaxTokens,
                            _ => return Err(stream_error(LlmErrorCode::Interrupted)),
                        });
                    }
                    "completed" => {
                        if let Some(outputs) = resp.get("output").and_then(Value::as_array) {
                            // A final output list is authoritative, even if empty.
                            // Never execute a streamed call retracted from that list.
                            let mut ids = BTreeSet::new();
                            for item in outputs
                                .iter()
                                .filter(|item| item["type"] == "function_call")
                            {
                                if item.get("status").is_some_and(|s| s != "completed")
                                    || non_empty_str(item.get("name")).is_none()
                                    || non_empty_str(item.get("arguments")).is_none()
                                    || !non_empty_str(item.get("call_id"))
                                        .is_some_and(|id| ids.insert(id))
                                {
                                    return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                                }
                            }
                            if ids.len() != self.tool_calls.len()
                                || self
                                    .tool_calls
                                    .values()
                                    .any(|acc| !ids.contains(acc.call_id.as_str()))
                            {
                                return Err(stream_error(LlmErrorCode::IncompleteToolCall));
                            }
                        }
                        self.stop_reason = Some(if self.saw_refusal {
                            StopReason::Refusal
                        } else if !self.tool_calls.is_empty() {
                            StopReason::ToolUse
                        } else {
                            StopReason::EndTurn
                        });
                    }
                    _ => return Err(stream_error(LlmErrorCode::InvalidStream)),
                }
            }
            "response.failed" | "error" => {
                return Err(self.extract_and_fail(payload));
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn terminal(&self) -> bool {
        self.stop_reason.is_some()
    }

    pub fn finalize(self, provider: &str, model: &str) -> CoreResult<ModelStepOutput> {
        if let Some(err) = self.terminal_error {
            return Err(CoreError::Llm(err));
        }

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

        let reason = self
            .stop_reason
            .ok_or_else(|| stream_error(LlmErrorCode::Interrupted))?;
        let tool_calls: Vec<ToolCallSpec> = self
            .tool_calls
            .into_values()
            .map(|acc| ToolCallSpec {
                call_id: acc.call_id,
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

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn parse_output_index(payload: &Value) -> Option<usize> {
    payload
        .get("output_index")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
}

fn effective_call_id(acc: &ResponsesToolCallAcc, idx: usize) -> String {
    if !acc.call_id.is_empty() {
        acc.call_id.clone()
    } else if !acc.item_id.is_empty() {
        acc.item_id.clone()
    } else {
        format!("call_{idx}")
    }
}
