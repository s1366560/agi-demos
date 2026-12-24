//! Gemini Live (`BidiGenerateContent`) realtime multimodal WebSocket broker and session.
//!
//! Supports 16kHz PCM16 audio streaming, ~1Hz JPEG video frames, `NON_BLOCKING`
//! function declarations, in-memory `sessionResumption`, `goAway` handling, and
//! client/server barge-in over DNS-pinned WebSockets.

use std::collections::VecDeque;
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
    is_fatal_session_error, parse_pcm_sample_rate, read_next_ws_json, redact_url_for_display,
    sanitize_extra_headers, send_ws_close_bounded, LlmResult, PinnedWsStream, RealtimeClientFrame,
    RealtimeModelBroker, RealtimeServerEvent, RealtimeSession, RealtimeSessionConfig,
    RedactedSecret,
};

/// Default Google Gemini Live `BidiGenerateContent` WebSocket endpoint.
pub const GEMINI_LIVE_DEFAULT_WS_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Default input PCM16 sample rate for Gemini Live (16 kHz mono).
pub const GEMINI_DEFAULT_AUDIO_SAMPLE_RATE_HZ: u32 = 16_000;

/// Default output PCM16 sample rate returned by Gemini Live (24 kHz mono).
const GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE_HZ: u32 = 24_000;

/// Host-brokered Gemini Live WebSocket client factory.
#[derive(Clone)]
pub struct GeminiLiveBroker {
    api_key: RedactedSecret,
    model: String,
    base_url: String,
    policy: NetGuardPolicy,
    extra_headers: Vec<(String, String)>,
}

impl fmt::Debug for GeminiLiveBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_names: Vec<&str> = self.extra_headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("GeminiLiveBroker")
            .field("provider", &"gemini")
            .field("model", &self.model)
            .field("base_url", &redact_url_for_display(&self.base_url))
            .field("api_key", &self.api_key)
            .field("allow_loopback", &self.policy.allow_loopback)
            .field("extra_header_names", &header_names)
            .finish()
    }
}

impl GeminiLiveBroker {
    /// Construct a fail-closed Gemini Live broker using the canonical Google WSS endpoint.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: RedactedSecret::new(api_key),
            model: model.into().trim().to_string(),
            base_url: GEMINI_LIVE_DEFAULT_WS_URL.to_string(),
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
            // Pass the Gemini API key in a request header rather than a URL query parameter
            // so URLs in transport diagnostics or intermediaries never carry credentials.
            headers.push((
                "x-goog-api-key".to_string(),
                self.api_key.expose().to_string(),
            ));
        }
        headers
    }
}

#[async_trait]
impl RealtimeModelBroker for GeminiLiveBroker {
    fn provider(&self) -> &str {
        "gemini"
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
                "PROVIDER_FAILURE: Gemini Live model must not be empty".into(),
            ));
        }
        let audio_sample_rate_hz = if req.audio_sample_rate_hz == 0 {
            GEMINI_DEFAULT_AUDIO_SAMPLE_RATE_HZ
        } else {
            req.audio_sample_rate_hz
        };

        let headers = self.build_headers();
        let mut ws = dial_realtime_ws(&self.base_url, &headers, &self.policy).await?;

        let setup_payload = build_gemini_setup_message(&resolved_model, &req);
        tokio::time::timeout(
            self.policy.timeout,
            ws.send(Message::Text(setup_payload.to_string())),
        )
        .await
        .map_err(|_| {
            CoreError::Llm("CONNECT_FAILED: timed out sending Gemini Live setup frame".into())
        })?
        .map_err(|_| {
            CoreError::Llm("TRANSPORT_FAILED: failed to send Gemini Live setup frame".into())
        })?;

        Ok(Box::new(GeminiLiveSession {
            ws: Mutex::new(ws),
            model: resolved_model,
            audio_sample_rate_hz,
            resumption_handle: req
                .resumption_handle
                .map(|handle| handle.trim().to_string())
                .filter(|handle| !handle.is_empty()),
            pending_events: VecDeque::new(),
            closed: false,
        }))
    }
}

/// Active Gemini Live bidirectional session.
pub struct GeminiLiveSession {
    ws: Mutex<PinnedWsStream>,
    model: String,
    audio_sample_rate_hz: u32,
    resumption_handle: Option<String>,
    pending_events: VecDeque<RealtimeServerEvent>,
    closed: bool,
}

impl fmt::Debug for GeminiLiveSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiLiveSession")
            .field("model", &self.model)
            .field("audio_sample_rate_hz", &self.audio_sample_rate_hz)
            .field("has_resumption_handle", &self.resumption_handle.is_some())
            .field("closed", &self.closed)
            .finish()
    }
}

impl GeminiLiveSession {
    /// Latest in-memory session resumption handle received from Gemini Live, if any.
    pub fn resumption_handle(&self) -> Option<&str> {
        self.resumption_handle.as_deref()
    }

    async fn send_json(&mut self, value: &Value) -> LlmResult<()> {
        if self.closed {
            return Err(CoreError::Llm(
                "STREAM_INTERRUPTED: Gemini Live session is closed".into(),
            ));
        }
        self.ws
            .get_mut()
            .send(Message::Text(value.to_string()))
            .await
            .map_err(|_| {
                CoreError::Llm("TRANSPORT_FAILED: failed to send Gemini Live frame".into())
            })
    }

    fn decode_server_payload(&mut self, val: &Value) -> LlmResult<()> {
        if let Some(err_val) = val.get("error") {
            return Err(classify_server_json_error(err_val));
        }

        if let Some(update) = val.get("sessionResumptionUpdate") {
            let resumable = update
                .get("resumable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let new_handle = update
                .get("newHandle")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            self.resumption_handle = if resumable { new_handle } else { None };
            if val.get("setupComplete").is_none() && self.resumption_handle.is_some() {
                self.pending_events.push_back(RealtimeServerEvent::Ready {
                    resumption_handle: self.resumption_handle.clone(),
                });
            }
        }

        if val.get("setupComplete").is_some() {
            self.pending_events.push_back(RealtimeServerEvent::Ready {
                resumption_handle: self.resumption_handle.clone(),
            });
        }

        if let Some(go_away) = val.get("goAway") {
            let reason = go_away
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    go_away
                        .get("timeLeft")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|t| format!("timeLeft={t}"))
                });
            self.pending_events
                .push_back(RealtimeServerEvent::GoAway { reason });
        }

        if val
            .pointer("/voiceActivity/type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "ACTIVITY_START")
        {
            self.pending_events
                .push_back(RealtimeServerEvent::Interrupted);
        }

        if let Some(ids) = val
            .pointer("/toolCallCancellation/ids")
            .and_then(Value::as_array)
        {
            let call_ids: Vec<String> = ids
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if !call_ids.is_empty() {
                self.pending_events
                    .push_back(RealtimeServerEvent::ToolCallCancellation { call_ids });
            }
        }

        if let Some(content) = val.get("serverContent") {
            self.decode_server_content(content)?;
        }

        if let Some(calls) = val
            .pointer("/toolCall/functionCalls")
            .and_then(Value::as_array)
        {
            for call in calls {
                let Some(name) = call
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let call_id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let arguments = call
                    .get("args")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                self.pending_events
                    .push_back(RealtimeServerEvent::ToolCall {
                        call_id,
                        name: name.to_string(),
                        arguments,
                    });
            }
        }

        Ok(())
    }

    fn decode_server_content(&mut self, content: &Value) -> LlmResult<()> {
        if content
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.pending_events
                .push_back(RealtimeServerEvent::Interrupted);
        }

        if let Some(text) = content
            .pointer("/inputTranscription/text")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            let is_final = content
                .pointer("/inputTranscription/finished")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.pending_events
                .push_back(RealtimeServerEvent::TranscriptDelta {
                    text: text.to_string(),
                    is_final,
                });
        }

        if let Some(text) = content
            .pointer("/outputTranscription/text")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            let is_final = content
                .pointer("/outputTranscription/finished")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.pending_events
                .push_back(RealtimeServerEvent::TranscriptDelta {
                    text: text.to_string(),
                    is_final,
                });
        }

        if let Some(parts) = content
            .pointer("/modelTurn/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                if part
                    .get("thought")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        self.pending_events
                            .push_back(RealtimeServerEvent::TranscriptDelta {
                                text: text.to_string(),
                                is_final: false,
                            });
                    }
                }
                if let Some(inline) = part.get("inlineData") {
                    let mime = inline.get("mimeType").and_then(Value::as_str).unwrap_or("");
                    if mime.to_ascii_lowercase().starts_with("audio/pcm") {
                        if let Some(data_b64) = inline.get("data").and_then(Value::as_str) {
                            let pcm_le = BASE64_STANDARD.decode(data_b64).map_err(|_| {
                                CoreError::Llm(
                                    "INVALID_STREAM: invalid base64 PCM audio from Gemini Live"
                                        .into(),
                                )
                            })?;
                            if !pcm_le.is_empty() {
                                let sample_rate_hz = parse_pcm_sample_rate(
                                    mime,
                                    GEMINI_DEFAULT_OUTPUT_SAMPLE_RATE_HZ,
                                );
                                self.pending_events
                                    .push_back(RealtimeServerEvent::AudioOut {
                                        sample_rate_hz,
                                        pcm_le,
                                    });
                            }
                        }
                    }
                }
            }
        }

        let turn_complete = content
            .get("turnComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let in_progress = content
            .get("interactionStatus")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "IN_PROGRESS");
        if turn_complete && !in_progress {
            self.pending_events
                .push_back(RealtimeServerEvent::TurnComplete);
        }

        Ok(())
    }
}

#[async_trait]
impl RealtimeSession for GeminiLiveSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        if self.closed {
            return Err(CoreError::Llm(
                "STREAM_INTERRUPTED: Gemini Live session is closed".into(),
            ));
        }
        let payload = match frame {
            RealtimeClientFrame::AudioPcm16 {
                sample_rate_hz,
                pcm_le,
            } => {
                if pcm_le.is_empty() {
                    return Ok(());
                }
                let rate = if sample_rate_hz == 0 {
                    self.audio_sample_rate_hz
                } else {
                    sample_rate_hz
                };
                json!({
                    "realtimeInput": {
                        "audio": {
                            "mimeType": format!("audio/pcm;rate={rate}"),
                            "data": BASE64_STANDARD.encode(&pcm_le),
                        }
                    }
                })
            }
            RealtimeClientFrame::ImageFrame { mime_type, bytes } => {
                let mime = if mime_type.trim().is_empty() {
                    "image/jpeg"
                } else {
                    mime_type.trim()
                };
                json!({
                    "realtimeInput": {
                        "video": {
                            "mimeType": mime,
                            "data": BASE64_STANDARD.encode(&bytes),
                        }
                    }
                })
            }
            RealtimeClientFrame::Text { text } => {
                json!({
                    "clientContent": {
                        "turns": [{
                            "role": "user",
                            "parts": [{ "text": text }]
                        }],
                        "turnComplete": true
                    }
                })
            }
            RealtimeClientFrame::ToolResponse {
                call_id,
                name,
                output,
            } => {
                let response_obj = if output.is_object() {
                    output
                } else {
                    json!({ "output": output })
                };
                json!({
                    "toolResponse": {
                        "functionResponses": [{
                            "id": call_id,
                            "name": name,
                            "response": response_obj
                        }]
                    }
                })
            }
            RealtimeClientFrame::Interrupt => {
                json!({
                    "clientContent": {
                        "turns": [],
                        "turnComplete": false
                    }
                })
            }
        };
        self.send_json(&payload).await
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        loop {
            if self.closed {
                return None;
            }
            if let Some(event) = self.pending_events.pop_front() {
                return Some(Ok(event));
            }
            match read_next_ws_json(self.ws.get_mut(), "Gemini Live").await {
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
                    let prev_handle = self.resumption_handle.clone();
                    if let Err(err) = self.decode_server_payload(&parsed) {
                        self.pending_events.truncate(prev_len);
                        self.resumption_handle = prev_handle;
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

fn build_gemini_setup_message(model: &str, req: &RealtimeSessionConfig) -> Value {
    let full_model = if model.starts_with("models/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };

    let mut setup = Map::new();
    setup.insert("model".into(), json!(full_model));
    setup.insert(
        "generationConfig".into(),
        json!({ "responseModalities": ["AUDIO"] }),
    );
    if let Some(instruction) = req
        .system_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        setup.insert(
            "systemInstruction".into(),
            json!({ "parts": [{ "text": instruction }] }),
        );
    }
    setup.insert("inputAudioTranscription".into(), json!({}));
    setup.insert("outputAudioTranscription".into(), json!({}));
    setup.insert(
        "realtimeInputConfig".into(),
        json!({
            "automaticActivityDetection": {
                "silenceDurationMs": 260
            }
        }),
    );
    setup.insert(
        "contextWindowCompression".into(),
        json!({ "slidingWindow": {} }),
    );

    let resumption = match req
        .resumption_handle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(handle) => json!({ "handle": handle }),
        None => json!({}),
    };
    setup.insert("sessionResumption".into(), resumption);

    let declarations = normalize_gemini_function_declarations(&req.tools);
    if !declarations.is_empty() {
        setup.insert(
            "tools".into(),
            json!([{ "functionDeclarations": declarations }]),
        );
    }

    json!({ "setup": Value::Object(setup) })
}

fn normalize_gemini_function_declarations(tools: &[Value]) -> Vec<Value> {
    let mut declarations = Vec::new();
    for tool in tools {
        if let Some(existing) = tool.get("functionDeclarations").and_then(Value::as_array) {
            for item in existing {
                if let Some(decl) = build_non_blocking_declaration(item) {
                    declarations.push(decl);
                }
            }
            continue;
        }
        let inner = tool
            .get("function")
            .filter(|v| v.is_object())
            .unwrap_or(tool);
        if let Some(decl) = build_non_blocking_declaration(inner) {
            declarations.push(decl);
        }
    }
    declarations
}

fn build_non_blocking_declaration(raw: &Value) -> Option<Value> {
    let name = raw
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mut decl = Map::new();
    decl.insert("name".into(), json!(name));
    if let Some(desc) = raw.get("description").and_then(Value::as_str) {
        decl.insert("description".into(), json!(desc));
    }
    if let Some(schema) = raw
        .get("parametersJsonSchema")
        .or_else(|| raw.get("parameters"))
    {
        decl.insert("parametersJsonSchema".into(), schema.clone());
    }
    let behavior = raw
        .get("behavior")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("NON_BLOCKING");
    decl.insert("behavior".into(), json!(behavior));
    Some(Value::Object(decl))
}
