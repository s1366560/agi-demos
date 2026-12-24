//! OpenAI Realtime (`wss://api.openai.com/v1/realtime`) multimodal WebSocket broker and session.
//!
//! Supports 24kHz PCM16 audio streaming, `server_vad` turn detection and barge-in,
//! `input_image` frame uploads, and `function_call_output` tool responses over
//! DNS-pinned WebSockets.

use std::collections::{HashSet, VecDeque};
use std::fmt;

use agistack_core::ports::CoreError;
use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::NetGuardPolicy;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use futures::SinkExt;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use super::{
    classify_server_json_error, default_realtime_network_policy, dial_realtime_ws,
    is_fatal_session_error, read_next_ws_json, redact_url_for_display, sanitize_extra_headers,
    send_ws_close_bounded, validate_realtime_ws_url, LlmResult, PinnedWsStream,
    RealtimeClientFrame, RealtimeModelBroker, RealtimeServerEvent, RealtimeSession,
    RealtimeSessionConfig, RedactedSecret,
};

/// Default OpenAI Realtime WebSocket endpoint.
pub const OPENAI_REALTIME_DEFAULT_WS_URL: &str = "wss://api.openai.com/v1/realtime";

/// Default input/output PCM16 sample rate for OpenAI Realtime (24 kHz mono).
pub const OPENAI_DEFAULT_AUDIO_SAMPLE_RATE_HZ: u32 = 24_000;

/// Host-brokered OpenAI Realtime WebSocket client factory.
#[derive(Clone)]
pub struct OpenAiRealtimeBroker {
    api_key: RedactedSecret,
    model: String,
    base_url: String,
    policy: NetGuardPolicy,
    extra_headers: Vec<(String, String)>,
}

impl fmt::Debug for OpenAiRealtimeBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.extra_headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("OpenAiRealtimeBroker")
            .field("provider", &"openai")
            .field("model", &self.model)
            .field("base_url", &redact_url_for_display(&self.base_url))
            .field("api_key", &self.api_key)
            .field("allow_loopback", &self.policy.allow_loopback)
            .field("extra_header_names", &header_names)
            .finish()
    }
}

impl OpenAiRealtimeBroker {
    /// Construct a fail-closed OpenAI Realtime broker using the canonical OpenAI WSS endpoint.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: RedactedSecret::new(api_key),
            model: model.into().trim().to_string(),
            base_url: OPENAI_REALTIME_DEFAULT_WS_URL.to_string(),
            policy: default_realtime_network_policy(),
            extra_headers: Vec::new(),
        }
    }

    /// Override the upstream WebSocket URL (validated against `NetGuardPolicy` on open).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        let trimmed = base_url.into();
        if !trimmed.trim().is_empty() {
            self.base_url = trimmed.trim().to_string();
        }
        self
    }

    /// Set the explicit `NetGuardPolicy` enforced for DNS-pinned dialing.
    pub fn with_network_policy(mut self, policy: NetGuardPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Toggle loopback allowance on the broker's `NetGuardPolicy`.
    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.policy.allow_loopback = allow;
        self
    }

    /// Attach additional non-auth headers to the WebSocket upgrade request.
    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = sanitize_extra_headers(&headers);
        self
    }

    fn build_headers(&self) -> Vec<(String, String)> {
        let mut headers = sanitize_extra_headers(&self.extra_headers);
        if !self.api_key.is_empty() {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key.expose()),
            ));
        }
        headers
    }

    fn build_session_url(&self, model: &str) -> LlmResult<String> {
        let mut parsed = validate_realtime_ws_url(&self.base_url, &self.policy)?;
        let path = parsed.path().to_string();
        if path.len() > 1 && path.ends_with('/') {
            let trimmed = path.trim_end_matches('/');
            parsed.set_path(if trimmed.is_empty() { "/" } else { trimmed });
        }
        let has_model_param = parsed
            .query_pairs()
            .any(|(k, _)| k.eq_ignore_ascii_case("model"));
        if !has_model_param && !model.trim().is_empty() {
            parsed.query_pairs_mut().append_pair("model", model.trim());
        }
        Ok(parsed.to_string())
    }
}

#[async_trait]
impl RealtimeModelBroker for OpenAiRealtimeBroker {
    fn provider(&self) -> &str {
        "openai"
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn open_session(
        &self,
        req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        let resolved_model = if req.model.trim().is_empty() {
            self.model.trim().to_string()
        } else {
            req.model.trim().to_string()
        };
        if resolved_model.is_empty() {
            return Err(CoreError::Llm(
                "PROVIDER_FAILURE: OpenAI Realtime model must not be empty".into(),
            ));
        }
        let audio_sample_rate_hz = if req.audio_sample_rate_hz == 0 {
            OPENAI_DEFAULT_AUDIO_SAMPLE_RATE_HZ
        } else {
            req.audio_sample_rate_hz
        };

        let ws_url = self.build_session_url(&resolved_model)?;
        let headers = self.build_headers();
        let mut ws = dial_realtime_ws(&ws_url, &headers, &self.policy).await?;

        let session_update = build_openai_session_update(&req, audio_sample_rate_hz);
        tokio::time::timeout(
            self.policy.timeout,
            ws.send(Message::Text(session_update.to_string())),
        )
        .await
        .map_err(|_| {
            CoreError::Llm(
                "CONNECT_FAILED: timed out sending OpenAI Realtime session.update".into(),
            )
        })?
        .map_err(|_| {
            CoreError::Llm("TRANSPORT_FAILED: failed to send OpenAI Realtime session.update".into())
        })?;

        Ok(Box::new(OpenAiRealtimeSession {
            ws: Mutex::new(ws),
            model: resolved_model,
            audio_sample_rate_hz,
            pending_events: VecDeque::new(),
            emitted_call_ids: HashSet::new(),
            closed: false,
        }))
    }
}

/// Active OpenAI Realtime bidirectional session.
pub struct OpenAiRealtimeSession {
    ws: Mutex<PinnedWsStream>,
    model: String,
    audio_sample_rate_hz: u32,
    pending_events: VecDeque<RealtimeServerEvent>,
    emitted_call_ids: HashSet<String>,
    closed: bool,
}

impl fmt::Debug for OpenAiRealtimeSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiRealtimeSession")
            .field("model", &self.model)
            .field("audio_sample_rate_hz", &self.audio_sample_rate_hz)
            .field("closed", &self.closed)
            .finish()
    }
}

impl OpenAiRealtimeSession {
    async fn send_json(&mut self, value: &Value) -> LlmResult<()> {
        if self.closed {
            return Err(CoreError::Llm(
                "STREAM_INTERRUPTED: OpenAI Realtime session is closed".into(),
            ));
        }
        self.ws
            .get_mut()
            .send(Message::Text(value.to_string()))
            .await
            .map_err(|_| {
                CoreError::Llm("TRANSPORT_FAILED: failed to send OpenAI Realtime frame".into())
            })
    }

    fn decode_server_payload(&mut self, val: &Value) -> LlmResult<()> {
        let Some(event_type) = val.get("type").and_then(Value::as_str) else {
            return Err(CoreError::Llm(
                "INVALID_STREAM: OpenAI Realtime event missing type".into(),
            ));
        };

        match event_type {
            "session.created"
            | "input_audio_buffer.speech_stopped"
            | "input_audio_buffer.committed" => {}
            "session.updated" => {
                self.pending_events.push_back(RealtimeServerEvent::Ready {
                    resumption_handle: None,
                });
            }
            "input_audio_buffer.speech_started" => {
                self.pending_events
                    .push_back(RealtimeServerEvent::Interrupted);
            }
            "conversation.item.input_audio_transcription.completed" => {
                if let Some(text) = val
                    .get("transcript")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.pending_events
                        .push_back(RealtimeServerEvent::TranscriptDelta {
                            text: text.to_string(),
                            is_final: true,
                        });
                }
            }
            "response.output_audio_transcript.delta"
            | "response.audio_transcript.delta"
            | "response.output_text.delta"
            | "response.text.delta" => {
                if let Some(delta) = val
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.pending_events
                        .push_back(RealtimeServerEvent::TranscriptDelta {
                            text: delta.to_string(),
                            is_final: false,
                        });
                }
            }
            "response.output_audio_transcript.done"
            | "response.audio_transcript.done"
            | "response.output_text.done"
            | "response.text.done" => {
                if let Some(text) = val
                    .get("transcript")
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.pending_events
                        .push_back(RealtimeServerEvent::TranscriptDelta {
                            text: text.to_string(),
                            is_final: true,
                        });
                }
            }
            "response.output_audio.delta" | "response.audio.delta" => {
                if let Some(delta_b64) = val.get("delta").and_then(Value::as_str) {
                    let pcm_le = BASE64_STANDARD.decode(delta_b64).map_err(|_| {
                        CoreError::Llm(
                            "INVALID_STREAM: invalid base64 PCM audio from OpenAI Realtime".into(),
                        )
                    })?;
                    if !pcm_le.is_empty() {
                        self.pending_events
                            .push_back(RealtimeServerEvent::AudioOut {
                                sample_rate_hz: self.audio_sample_rate_hz,
                                pcm_le,
                            });
                    }
                }
            }
            "response.function_call_arguments.done" => {
                let call_id = val
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        val.get("item_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    });
                self.push_function_call_if_new(
                    call_id,
                    val.get("name").and_then(Value::as_str),
                    val.get("arguments"),
                )?;
            }
            "response.output_item.done" => {
                if let Some(item) = val.get("item") {
                    self.decode_output_function_call(item)?;
                }
            }
            "response.done" => {
                self.decode_response_done(val)?;
            }
            "session.expiring" | "go_away" => {
                let reason = val
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.pending_events
                    .push_back(RealtimeServerEvent::GoAway { reason });
            }
            "error" => {
                let err_obj = val.get("error").unwrap_or(&Value::Null);
                let benign_cancel = err_obj
                    .get("code")
                    .and_then(Value::as_str)
                    .is_some_and(|c| c == "response_cancel_not_active");
                if !benign_cancel {
                    return Err(classify_server_json_error(err_obj));
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn decode_output_function_call(&mut self, item: &Value) -> LlmResult<()> {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            return Ok(());
        }
        let status_ok = item
            .get("status")
            .and_then(Value::as_str)
            .is_none_or(|s| s == "completed");
        if !status_ok {
            return Ok(());
        }
        let call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        self.push_function_call_if_new(
            call_id,
            item.get("name").and_then(Value::as_str),
            item.get("arguments"),
        )
    }

    fn push_function_call_if_new(
        &mut self,
        call_id: Option<&str>,
        name: Option<&str>,
        raw_args: Option<&Value>,
    ) -> LlmResult<()> {
        let Some(name) = name.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        let Some(call_id) = call_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if self.emitted_call_ids.contains(call_id) {
            return Ok(());
        }
        let arguments = parse_tool_arguments(raw_args)?;
        self.emitted_call_ids.insert(call_id.to_string());
        self.pending_events
            .push_back(RealtimeServerEvent::ToolCall {
                call_id: call_id.to_string(),
                name: name.to_string(),
                arguments,
            });
        Ok(())
    }

    fn decode_response_done(&mut self, val: &Value) -> LlmResult<()> {
        let response = val.get("response").unwrap_or(&Value::Null);
        let status = response
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed");
        if status == "cancelled" {
            self.emitted_call_ids.clear();
            self.pending_events
                .push_back(RealtimeServerEvent::Interrupted);
            return Ok(());
        }
        if status == "failed" {
            self.emitted_call_ids.clear();
            let err_obj = response
                .pointer("/status_details/error")
                .unwrap_or(&Value::Null);
            return Err(classify_server_json_error(err_obj));
        }
        if status == "incomplete" {
            self.emitted_call_ids.clear();
            let reason = response
                .pointer("/status_details/reason")
                .and_then(Value::as_str)
                .unwrap_or("");
            return match reason {
                "turn_detected" => {
                    self.pending_events
                        .push_back(RealtimeServerEvent::Interrupted);
                    Ok(())
                }
                "max_output_tokens" => Err(CoreError::Llm(
                    "OUTPUT_LIMIT: OpenAI Realtime response reached max_output_tokens".into(),
                )),
                _ => Err(CoreError::Llm(
                    "PROVIDER_FAILURE: OpenAI Realtime response ended incomplete".into(),
                )),
            };
        }

        if let Some(items) = response.get("output").and_then(Value::as_array) {
            for item in items {
                self.decode_output_function_call(item)?;
            }
        }
        self.emitted_call_ids.clear();
        self.pending_events
            .push_back(RealtimeServerEvent::TurnComplete);
        Ok(())
    }
}

#[async_trait]
impl RealtimeSession for OpenAiRealtimeSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        if self.closed {
            return Err(CoreError::Llm(
                "STREAM_INTERRUPTED: OpenAI Realtime session is closed".into(),
            ));
        }
        match frame {
            RealtimeClientFrame::AudioPcm16 {
                sample_rate_hz: _,
                pcm_le,
            } => {
                if pcm_le.is_empty() {
                    return Ok(());
                }
                let msg = json!({
                    "type": "input_audio_buffer.append",
                    "audio": BASE64_STANDARD.encode(&pcm_le),
                });
                self.send_json(&msg).await
            }
            RealtimeClientFrame::ImageFrame { mime_type, bytes } => {
                let mime = if mime_type.trim().is_empty() {
                    "image/jpeg"
                } else {
                    mime_type.trim()
                };
                let image_url = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(&bytes));
                let msg = json!({
                    "type": "conversation.item.create",
                    "item": {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_image",
                            "image_url": image_url
                        }]
                    }
                });
                self.send_json(&msg).await
            }
            RealtimeClientFrame::Text { text } => {
                let item = json!({
                    "type": "conversation.item.create",
                    "item": {
                        "type": "message",
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": text
                        }]
                    }
                });
                self.send_json(&item).await?;
                self.send_json(&json!({ "type": "response.create" })).await
            }
            RealtimeClientFrame::ToolResponse {
                call_id,
                name: _,
                output,
            } => {
                let output_str = match output {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                let item = json!({
                    "type": "conversation.item.create",
                    "item": {
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output_str
                    }
                });
                self.send_json(&item).await?;
                self.send_json(&json!({ "type": "response.create" })).await
            }
            RealtimeClientFrame::Interrupt => {
                self.send_json(&json!({ "type": "response.cancel" })).await
            }
        }
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        loop {
            if self.closed {
                return None;
            }
            if let Some(event) = self.pending_events.pop_front() {
                return Some(Ok(event));
            }
            match read_next_ws_json(self.ws.get_mut(), "OpenAI Realtime").await {
                None => {
                    self.closed = true;
                    return None;
                }
                Some(Err(err)) => {
                    self.closed = true;
                    return Some(Err(err));
                }
                Some(Ok(parsed)) => {
                    let prev_len = self.pending_events.len();
                    let prev_call_ids = self.emitted_call_ids.clone();
                    if let Err(err) = self.decode_server_payload(&parsed) {
                        self.pending_events.truncate(prev_len);
                        self.emitted_call_ids = prev_call_ids;
                        if is_fatal_session_error(&err) {
                            self.closed = true;
                        }
                        return Some(Err(err));
                    }
                }
            }
        }
    }

    async fn close(&mut self) -> LlmResult<()> {
        self.pending_events.clear();
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        send_ws_close_bounded(self.ws.get_mut()).await;
        Ok(())
    }
}

fn build_openai_session_update(req: &RealtimeSessionConfig, sample_rate_hz: u32) -> Value {
    let mut session = Map::new();
    session.insert("type".into(), json!("realtime"));
    session.insert("output_modalities".into(), json!(["audio"]));
    if let Some(instruction) = req
        .system_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        session.insert("instructions".into(), json!(instruction));
    }

    let tools = normalize_openai_tools(&req.tools);
    if !tools.is_empty() {
        session.insert("tools".into(), Value::Array(tools));
    }

    session.insert(
        "audio".into(),
        json!({
            "input": {
                "format": { "type": "audio/pcm", "rate": sample_rate_hz },
                "turn_detection": {
                    "type": "server_vad",
                    "silence_duration_ms": 270,
                    "prefix_padding_ms": 300,
                    "create_response": true,
                    "interrupt_response": true
                }
            },
            "output": {
                "format": { "type": "audio/pcm", "rate": sample_rate_hz }
            }
        }),
    );

    json!({
        "type": "session.update",
        "session": Value::Object(session)
    })
}

fn normalize_openai_tools(tools: &[Value]) -> Vec<Value> {
    let mut normalized = Vec::new();
    for tool in tools {
        let inner = tool
            .get("function")
            .filter(|v| v.is_object())
            .unwrap_or(tool);
        let Some(name) = inner
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let mut entry = Map::new();
        entry.insert("type".into(), json!("function"));
        entry.insert("name".into(), json!(name));
        if let Some(desc) = inner.get("description").and_then(Value::as_str) {
            entry.insert("description".into(), json!(desc));
        }
        if let Some(params) = inner
            .get("parameters")
            .or_else(|| inner.get("parametersJsonSchema"))
        {
            entry.insert("parameters".into(), params.clone());
        }
        normalized.push(Value::Object(entry));
    }
    normalized
}

fn parse_tool_arguments(raw: Option<&Value>) -> LlmResult<Value> {
    match raw {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str::<Value>(trimmed).map_err(|_| {
                    CoreError::Llm(
                        "INCOMPLETE_TOOL_CALL: invalid JSON tool arguments from OpenAI Realtime"
                            .into(),
                    )
                })
            }
        }
        Some(other) => Ok(other.clone()),
    }
}
