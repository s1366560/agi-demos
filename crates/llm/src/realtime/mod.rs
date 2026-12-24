//! Host-brokered realtime multimodal LLM WebSocket transport.
//!
//! Provides DNS-pinned, SSRF-hardened WebSocket brokers for Gemini Live
//! (`BidiGenerateContent`) and OpenAI Realtime (`wss://api.openai.com/v1/realtime`).
//! All upstream dials flow strictly through `agistack_net_guard::ws::connect_ws_pinned`
//! and never expose raw API keys in `Debug`, `Display`, tracing, or errors.

pub mod gemini_live;
pub mod openai_realtime;

use std::fmt;
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use agistack_net_guard::tokio_tungstenite::tungstenite::protocol::CloseFrame;
use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use agistack_net_guard::url::{Host, Url};
use agistack_net_guard::ws::connect_ws_pinned;
use agistack_net_guard::{
    validate_and_resolve_ws, validate_ws_url_static, NetGuardError, NetGuardPolicy,
};
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpStream;

use crate::error::{classify_http_error, classify_stream_error};

pub use gemini_live::{
    GeminiLiveBroker, GeminiLiveSession, GEMINI_DEFAULT_AUDIO_SAMPLE_RATE_HZ,
    GEMINI_LIVE_DEFAULT_WS_URL,
};
pub use openai_realtime::{
    OpenAiRealtimeBroker, OpenAiRealtimeSession, OPENAI_DEFAULT_AUDIO_SAMPLE_RATE_HZ,
    OPENAI_REALTIME_DEFAULT_WS_URL,
};

/// Canonical error type for realtime LLM transport operations.
pub type LlmError = CoreError;

/// Canonical result type for realtime LLM transport operations.
pub type LlmResult<T> = CoreResult<T>;

pub(crate) type PinnedWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Default maximum WebSocket frame/message size for realtime multimodal streams (16 MiB).
pub(crate) const DEFAULT_REALTIME_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Configuration passed when opening an upstream realtime multimodal session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RealtimeSessionConfig {
    pub model: String,
    pub system_instruction: Option<String>,
    pub tools: Vec<Value>,
    pub resumption_handle: Option<String>,
    pub audio_sample_rate_hz: u32,
}

/// Outbound frames sent from the Host to a realtime multimodal model session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RealtimeClientFrame {
    AudioPcm16 {
        sample_rate_hz: u32,
        pcm_le: Vec<u8>,
    },
    ImageFrame {
        mime_type: String,
        bytes: Vec<u8>,
    },
    Text {
        text: String,
    },
    ToolResponse {
        call_id: String,
        name: String,
        output: Value,
    },
    Interrupt,
}

/// Inbound events decoded from an upstream realtime multimodal model session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RealtimeServerEvent {
    Ready {
        resumption_handle: Option<String>,
    },
    TranscriptDelta {
        text: String,
        is_final: bool,
    },
    AudioOut {
        sample_rate_hz: u32,
        pcm_le: Vec<u8>,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    ToolCallCancellation {
        call_ids: Vec<String>,
    },
    Interrupted,
    GoAway {
        reason: Option<String>,
    },
    TurnComplete,
}

/// Active bidirectional realtime multimodal session owned by the Host.
#[async_trait]
pub trait RealtimeSession: Send + Sync {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()>;
    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>>;
    async fn close(&mut self) -> LlmResult<()>;
}

/// Host-brokered factory for opening DNS-pinned realtime multimodal sessions.
#[async_trait]
pub trait RealtimeModelBroker: Send + Sync {
    fn provider(&self) -> &str;
    fn model(&self) -> &str;
    async fn open_session(&self, req: RealtimeSessionConfig)
        -> LlmResult<Box<dyn RealtimeSession>>;
}

/// Secret wrapper that never prints raw credentials in `Debug` or `Display`.
#[derive(Clone)]
pub(crate) struct RedactedSecret(String);

impl RedactedSecret {
    pub(crate) fn new(secret: impl Into<String>) -> Self {
        Self(secret.into().trim().to_string())
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Default fail-closed `NetGuardPolicy` for realtime multimodal WebSocket brokers.
pub fn default_realtime_network_policy() -> NetGuardPolicy {
    NetGuardPolicy::strict().with_max_response_bytes(DEFAULT_REALTIME_MAX_MESSAGE_BYTES)
}

/// Bounded grace window when sending a WebSocket Close frame during session shutdown.
const CLOSE_FRAME_TIMEOUT: Duration = Duration::from_secs(2);

/// Strip reserved RFC 6455 handshake headers that callers must not override.
pub(crate) fn sanitize_extra_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| !is_reserved_ws_header(name))
        .cloned()
        .collect()
}

fn is_reserved_ws_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "host" | "upgrade" | "connection")
        || lower.starts_with("sec-websocket-")
}

/// Strip userinfo, query parameters, and fragments from a URL before logging or `Debug` output.
///
/// Any opaque, hostless, or non-HTTP(S)/WS(S) URL is collapsed to `"[REDACTED_URL]"` so
/// malformed strings such as `"sk-secret:443/ws"` or `"data:text/plain,sk-secret"` cannot leak.
pub(crate) fn redact_url_for_display(raw_url: &str) -> String {
    match Url::parse(raw_url.trim()) {
        Ok(mut url)
            if matches!(url.scheme(), "ws" | "wss" | "http" | "https")
                && !url.cannot_be_a_base()
                && url.has_host() =>
        {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        _ => "[REDACTED_URL]".to_string(),
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Some(Host::Domain(domain)) => domain
            .trim_end_matches('.')
            .eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Validate a realtime WebSocket base URL against `policy`.
///
/// Enforces:
/// - Only `wss://` is allowed for non-loopback hosts.
/// - Plaintext `ws://` is permitted strictly for loopback IP literals or exact `localhost`
///   when `policy.allow_loopback` is true.
/// - URL userinfo credentials and `#fragment` components are rejected.
/// - All static `NetGuardPolicy` host/IP/SSRF rules are enforced.
pub fn validate_realtime_ws_url(raw_url: &str, policy: &NetGuardPolicy) -> LlmResult<Url> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|_| CoreError::Llm("SSRF_DENIED: invalid realtime WebSocket URL".into()))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Llm(
            "SSRF_DENIED: credentials in realtime WebSocket URL userinfo are disallowed".into(),
        ));
    }

    if parsed.fragment().is_some() {
        return Err(CoreError::Llm(
            "SSRF_DENIED: fragments are disallowed in realtime WebSocket URLs".into(),
        ));
    }

    match parsed.scheme() {
        "wss" => {}
        "ws" => {
            if !is_loopback_host(&parsed) {
                return Err(CoreError::Llm(
                    "SSRF_DENIED: plaintext ws:// is disallowed for non-loopback realtime hosts"
                        .into(),
                ));
            }
            if !policy.allow_loopback {
                return Err(CoreError::Llm(
                    "SSRF_DENIED: loopback realtime WebSocket host is disallowed by network policy"
                        .into(),
                ));
            }
        }
        _ => {
            return Err(CoreError::Llm(
                "SSRF_DENIED: disallowed realtime WebSocket URL scheme (expected wss://)".into(),
            ));
        }
    }

    validate_ws_url_static(parsed.as_str(), policy).map_err(map_net_guard_error)?;
    Ok(parsed)
}

/// Dial an upstream realtime WebSocket strictly through `agistack_net_guard::ws::connect_ws_pinned`.
pub(crate) async fn dial_realtime_ws(
    raw_url: &str,
    headers: &[(String, String)],
    policy: &NetGuardPolicy,
) -> LlmResult<PinnedWsStream> {
    let validated = validate_realtime_ws_url(raw_url, policy)?;
    let mut dial_policy = policy.clone();
    if validated.scheme() == "ws" {
        // Plaintext ws:// is strictly confined to loopback targets even if a
        // caller enabled broader private/special IP flags on `policy`.
        dial_policy.allow_private_ips = false;
        dial_policy.allow_special_ips = false;
        dial_policy.allow_synthetic_dns = false;

        if matches!(validated.host(), Some(Host::Domain(_))) {
            // Resolve exact `localhost` once, verify every resolved address is strictly loopback,
            // and pin the verified loopback IP literal before dialing so plaintext `ws://` can
            // never leave loopback or trigger secondary DNS resolution.
            let target = validate_and_resolve_ws(validated.as_str(), &dial_policy)
                .await
                .map_err(map_net_guard_error)?;
            let addrs = target.addrs();
            if addrs.is_empty()
                || !addrs
                    .iter()
                    .all(|a| a.ip().is_loopback() || a.ip().to_canonical().is_loopback())
            {
                return Err(CoreError::Llm(
                    "SSRF_DENIED: plaintext ws:// host resolved to non-loopback address".into(),
                ));
            }

            let mut tried_ips = Vec::new();
            let mut last_err = None;
            for addr in addrs {
                let ip = addr.ip();
                if tried_ips.contains(&ip) {
                    continue;
                }
                tried_ips.push(ip);
                let (pinned_url, pinned_headers) = pin_loopback_ws_target(&validated, ip, headers)?;
                let mut ip_policy = dial_policy.clone();
                if !ip_policy.allowed_hosts.is_empty() {
                    ip_policy.allowed_hosts.push(ip.to_string());
                }
                tracing::debug!(
                    target = %redact_url_for_display(pinned_url.as_str()),
                    "dialing loopback-pinned realtime WebSocket"
                );
                match connect_ws_pinned(pinned_url.as_str(), &pinned_headers, &ip_policy).await {
                    Ok((ws, _resp)) => return Ok(ws),
                    Err(err) => {
                        let mapped = map_net_guard_error(err);
                        if matches!(
                            &mapped,
                            CoreError::Llm(msg)
                                if msg.starts_with("SSRF_DENIED:")
                                    || msg.starts_with("AUTH_ERROR:")
                                    || msg.starts_with("RATE_LIMITED:")
                                    || msg.starts_with("INSUFFICIENT_QUOTA:")
                        ) {
                            return Err(mapped);
                        }
                        last_err = Some(mapped);
                    }
                }
            }
            return Err(last_err.unwrap_or_else(|| {
                CoreError::Llm("CONNECT_FAILED: realtime WebSocket loopback connect failed".into())
            }));
        }
    }

    tracing::debug!(
        target = %redact_url_for_display(validated.as_str()),
        "dialing DNS-pinned realtime WebSocket"
    );

    let (ws, _resp) = connect_ws_pinned(validated.as_str(), headers, &dial_policy)
        .await
        .map_err(map_net_guard_error)?;
    Ok(ws)
}

/// Rewrite a validated `ws://localhost` URL to its verified loopback IP literal while
/// preserving the original `Host: localhost[:port]` HTTP upgrade header.
fn pin_loopback_ws_target(
    validated: &Url,
    ip: std::net::IpAddr,
    headers: &[(String, String)],
) -> LlmResult<(Url, Vec<(String, String)>)> {
    let mut pinned_url = validated.clone();
    if pinned_url.set_ip_host(ip).is_err() {
        return Err(CoreError::Llm(
            "SSRF_DENIED: failed to pin loopback IP host for ws://".into(),
        ));
    }
    let mut pinned_headers = headers.to_vec();
    if let Some(domain) = validated.host_str() {
        let host_header = match validated.port() {
            Some(port) => format!("{domain}:{port}"),
            None => domain.to_string(),
        };
        pinned_headers.push(("Host".to_string(), host_header));
    }
    Ok((pinned_url, pinned_headers))
}

/// Convert `NetGuardError` into a controlled `LlmError` that never copies raw URLs,
/// query strings, untrusted schemes, HTTP bodies, or credentials.
pub(crate) fn map_net_guard_error(err: NetGuardError) -> LlmError {
    match err {
        NetGuardError::InvalidUrl(_) => {
            CoreError::Llm("SSRF_DENIED: invalid realtime WebSocket URL".into())
        }
        NetGuardError::DisallowedScheme(_) => CoreError::Llm(
            "SSRF_DENIED: disallowed realtime WebSocket URL scheme (expected wss://)".into(),
        ),
        NetGuardError::MissingHost => {
            CoreError::Llm("SSRF_DENIED: realtime WebSocket URL missing host".into())
        }
        NetGuardError::BlockedHost { reason, .. } => CoreError::Llm(format!(
            "SSRF_DENIED: realtime WebSocket host blocked ({reason})"
        )),
        NetGuardError::BlockedIp { reason, .. } => CoreError::Llm(format!(
            "SSRF_DENIED: realtime WebSocket IP blocked ({reason})"
        )),
        NetGuardError::SyntheticDns => {
            CoreError::Llm("SSRF_DENIED: synthetic DNS answer blocked".into())
        }
        NetGuardError::MixedDns => CoreError::Llm("SSRF_DENIED: mixed DNS answer blocked".into()),
        NetGuardError::DnsLookupFailed { .. } => {
            CoreError::Llm("SSRF_DENIED: DNS lookup failed for realtime WebSocket host".into())
        }
        NetGuardError::NoResolvedAddresses { .. } => {
            CoreError::Llm("SSRF_DENIED: realtime WebSocket host resolved to no addresses".into())
        }
        NetGuardError::RedirectsDisallowed => CoreError::Llm(
            "SSRF_DENIED: HTTP redirects are disallowed for realtime WebSocket".into(),
        ),
        NetGuardError::ClientInit(_) => CoreError::Llm(
            "PROVIDER_FAILURE: invalid realtime WebSocket client configuration".into(),
        ),
        NetGuardError::Transport(detail) => classify_ws_transport_error(&detail),
        NetGuardError::ResponseTooLarge { limit } => CoreError::Llm(format!(
            "INVALID_STREAM: realtime WebSocket message exceeded {limit} bytes"
        )),
        NetGuardError::InvalidUtf8(_) | NetGuardError::InvalidJson(_) => {
            CoreError::Llm("INVALID_STREAM: invalid realtime WebSocket payload".into())
        }
    }
}

fn classify_ws_transport_error(detail: &str) -> LlmError {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("http error: 401") || lower.contains("401 unauthorized") {
        return CoreError::Llm("AUTH_ERROR: realtime WebSocket upgrade rejected (HTTP 401)".into());
    }
    if lower.contains("http error: 403") || lower.contains("403 forbidden") {
        return CoreError::Llm("AUTH_ERROR: realtime WebSocket upgrade rejected (HTTP 403)".into());
    }
    if lower.contains("http error: 402") {
        return CoreError::Llm(
            "INSUFFICIENT_QUOTA: realtime WebSocket upgrade rejected (HTTP 402)".into(),
        );
    }
    if lower.contains("http error: 429") {
        return CoreError::Llm(
            "RATE_LIMITED: realtime WebSocket upgrade rejected (HTTP 429)".into(),
        );
    }
    if lower.contains("http error: 5") {
        return CoreError::Llm(
            "PROVIDER_FAILURE: realtime WebSocket upstream temporarily unavailable".into(),
        );
    }
    if lower.contains("timed out") {
        return CoreError::Llm("CONNECT_FAILED: realtime WebSocket connection timed out".into());
    }
    if lower.contains("tls") || lower.contains("certificate") || lower.contains("rustls") {
        return CoreError::Llm("TLS_FAILED: realtime WebSocket TLS negotiation failed".into());
    }
    if lower.contains("tcp connect failed") || lower.contains("connection refused") {
        return CoreError::Llm("CONNECT_FAILED: realtime WebSocket connection refused".into());
    }
    CoreError::Llm("TRANSPORT_FAILED: realtime WebSocket transport failed".into())
}

/// Classify a provider in-band JSON error object without echoing upstream prose or secrets.
pub(crate) fn classify_server_json_error(err_val: &Value) -> LlmError {
    let status_u16 = err_val
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|c| u16::try_from(c).ok());
    let code_str = err_val
        .get("code")
        .and_then(Value::as_str)
        .or_else(|| err_val.get("status").and_then(Value::as_str))
        .or_else(|| err_val.get("type").and_then(Value::as_str));
    let message = err_val.get("message").and_then(Value::as_str).unwrap_or("");

    let normalized_code = match code_str {
        Some(c) if c.eq_ignore_ascii_case("UNAUTHENTICATED") => Some("unauthorized"),
        Some(c) if c.eq_ignore_ascii_case("PERMISSION_DENIED") => Some("unauthorized"),
        Some(c) if c.eq_ignore_ascii_case("RESOURCE_EXHAUSTED") => Some("rate_limit"),
        other => other,
    };

    if let Some(status) = status_u16 {
        let combined = match (
            normalized_code.map(str::trim).filter(|s| !s.is_empty()),
            message.trim(),
        ) {
            (Some(code), msg) if !msg.is_empty() => format!("{code}: {msg}"),
            (Some(code), _) => code.to_string(),
            (None, msg) => msg.to_string(),
        };
        return classify_http_error(status, &combined);
    }

    classify_stream_error(normalized_code, message)
}

/// Returns `true` when an error represents fatal stream/auth corruption that ends the session.
pub(crate) fn is_fatal_session_error(err: &LlmError) -> bool {
    matches!(
        err,
        CoreError::Llm(msg)
            if msg.starts_with("INVALID_STREAM:")
                || msg.starts_with("AUTH_ERROR:")
                || msg.starts_with("INSUFFICIENT_QUOTA:")
                || msg.starts_with("STREAM_INTERRUPTED:")
    )
}

/// Send a best-effort WebSocket Close frame bounded by [`CLOSE_FRAME_TIMEOUT`].
pub(crate) async fn send_ws_close_bounded(ws: &mut PinnedWsStream) {
    let _ = tokio::time::timeout(CLOSE_FRAME_TIMEOUT, ws.send(Message::Close(None))).await;
}

/// Classify a WebSocket close frame without copying untrusted close-reason text.
pub(crate) fn classify_ws_close_frame(frame: Option<CloseFrame<'_>>) -> Option<LlmResult<()>> {
    let close = frame?;
    match close.code {
        CloseCode::Normal | CloseCode::Away => None,
        CloseCode::Policy | CloseCode::Invalid => Some(Err(CoreError::Llm(
            "AUTH_ERROR: realtime session closed by upstream policy".into(),
        ))),
        other => Some(Err(CoreError::Llm(format!(
            "STREAM_INTERRUPTED: realtime session closed unexpectedly (code {})",
            u16::from(other)
        )))),
    }
}

/// Read the next JSON object frame (Text or Binary) from a pinned WebSocket,
/// replying to Ping frames and classifying Close/transport/JSON errors safely.
pub(crate) async fn read_next_ws_json(
    ws: &mut PinnedWsStream,
    provider_label: &str,
) -> Option<LlmResult<Value>> {
    loop {
        match ws.next().await {
            None => return None,
            Some(Err(_)) => {
                return Some(Err(CoreError::Llm(format!(
                    "STREAM_INTERRUPTED: {provider_label} WebSocket read failed"
                ))));
            }
            Some(Ok(Message::Ping(payload))) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                if let Some(Err(err)) = classify_ws_close_frame(frame) {
                    return Some(Err(err));
                }
                return None;
            }
            Some(Ok(Message::Text(text))) => {
                return match serde_json::from_str::<Value>(&text) {
                    Ok(val) if val.is_object() => Some(Ok(val)),
                    _ => Some(Err(CoreError::Llm(format!(
                        "INVALID_STREAM: invalid JSON frame from {provider_label}"
                    )))),
                };
            }
            Some(Ok(Message::Binary(bytes))) => {
                return match serde_json::from_slice::<Value>(&bytes) {
                    Ok(val) if val.is_object() => Some(Ok(val)),
                    _ => Some(Err(CoreError::Llm(format!(
                        "INVALID_STREAM: invalid binary JSON frame from {provider_label}"
                    )))),
                };
            }
        }
    }
}

/// Parse an integer `rate=<Hz>` parameter from a PCM MIME type such as `audio/pcm;rate=24000`.
pub(crate) fn parse_pcm_sample_rate(mime_type: &str, default_hz: u32) -> u32 {
    for part in mime_type.split(';').skip(1) {
        if let Some((k, v)) = part.split_once('=') {
            if k.trim().eq_ignore_ascii_case("rate") {
                if let Ok(rate) = v.trim().parse::<u32>() {
                    if rate > 0 {
                        return rate;
                    }
                }
            }
        }
    }
    default_hz
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redact_url_strips_query_fragment_userinfo_and_rejects_opaque_or_custom_schemes() {
        assert_eq!(
            redact_url_for_display("wss://user:pass@api.example.com/ws?key=secret#frag"),
            "wss://api.example.com/ws"
        );
        assert_eq!(redact_url_for_display("not a valid url"), "[REDACTED_URL]");
        assert_eq!(
            redact_url_for_display("sk-proj-secret-123:443/ws"),
            "[REDACTED_URL]"
        );
        assert_eq!(
            redact_url_for_display("data:text/plain,sk-secret"),
            "[REDACTED_URL]"
        );
        assert_eq!(
            redact_url_for_display("file:///etc/passwd"),
            "[REDACTED_URL]"
        );
    }

    #[test]
    fn validate_realtime_ws_url_enforces_scheme_userinfo_fragments_and_loopback_hosts() {
        let strict = default_realtime_network_policy();
        assert!(validate_realtime_ws_url(GEMINI_LIVE_DEFAULT_WS_URL, &strict).is_ok());
        assert!(validate_realtime_ws_url(OPENAI_REALTIME_DEFAULT_WS_URL, &strict).is_ok());

        for rejected in [
            "wss://user:pass@api.openai.com/v1/realtime",
            "wss://gateway.example.com/v1/realtime#frag",
            "ws://api.openai.com/v1/realtime",
            "https://api.openai.com/v1/realtime",
            "ws://127.0.0.1:8080/ws",
            "wss://10.0.0.1/ws",
        ] {
            let err = validate_realtime_ws_url(rejected, &strict).unwrap_err();
            assert!(
                err.to_string().contains("SSRF_DENIED"),
                "expected SSRF_DENIED for {rejected}, got {err}"
            );
        }

        // Opaque/custom schemes carrying secrets must never echo the scheme into errors.
        for secret_url in ["sk-proj-secret-123:443/ws", "data:text/plain,sk-secret"] {
            let err = validate_realtime_ws_url(secret_url, &strict).unwrap_err();
            let rendered = format!("{err} | {err:?}");
            assert!(rendered.contains("SSRF_DENIED"), "got: {rendered}");
            assert!(
                !rendered.contains("sk-proj-secret-123") && !rendered.contains("sk-secret"),
                "leaked secret in URL validation error: {rendered}"
            );
        }

        let allowlisted = strict
            .clone()
            .with_allowed_hosts(vec!["gateway.example.com".into()])
            .with_blocked_hosts(vec!["blocked.example.com".into()]);
        assert!(validate_realtime_ws_url("wss://gateway.example.com/ws", &allowlisted).is_ok());
        assert!(validate_realtime_ws_url("wss://other.example.com/ws", &allowlisted).is_err());
        assert!(validate_realtime_ws_url("wss://blocked.example.com/ws", &allowlisted).is_err());

        let loopback = strict.with_allow_loopback(true);
        assert!(validate_realtime_ws_url("ws://127.0.0.1:9000/ws", &loopback).is_ok());
        assert!(validate_realtime_ws_url("ws://localhost:9000/ws", &loopback).is_ok());
        assert!(validate_realtime_ws_url("ws://[::1]:9000/ws", &loopback).is_ok());
        assert!(validate_realtime_ws_url("ws://1.1.1.1/ws", &loopback).is_err());
        // Wildcard *.localhost must be rejected over plaintext ws://.
        let sub_err = validate_realtime_ws_url("ws://attacker.localhost:8080/ws", &loopback)
            .unwrap_err()
            .to_string();
        assert!(sub_err.contains("SSRF_DENIED"), "got: {sub_err}");
        // Fragments must be rejected even on loopback.
        let frag_err = validate_realtime_ws_url("ws://127.0.0.1:9000/ws#secret", &loopback)
            .unwrap_err()
            .to_string();
        assert!(frag_err.contains("SSRF_DENIED"), "got: {frag_err}");
    }

    #[test]
    fn sanitize_extra_headers_strips_reserved_ws_handshake_headers() {
        let cleaned = sanitize_extra_headers(&[
            ("Host".into(), "evil.example.com".into()),
            ("Upgrade".into(), "h2c".into()),
            ("Connection".into(), "close".into()),
            ("Sec-WebSocket-Key".into(), "forged".into()),
            ("Sec-WebSocket-Version".into(), "12".into()),
            ("X-Custom-Header".into(), "kept".into()),
        ]);
        assert_eq!(cleaned, vec![("X-Custom-Header".into(), "kept".into())]);
    }

    #[test]
    fn parse_pcm_sample_rate_extracts_rate_or_falls_back() {
        assert_eq!(
            parse_pcm_sample_rate("audio/pcm;rate=24000", 16_000),
            24_000
        );
        assert_eq!(
            parse_pcm_sample_rate("audio/pcm; channels=1; RATE=16000", 24_000),
            16_000
        );
        assert_eq!(parse_pcm_sample_rate("audio/pcm", 24_000), 24_000);
        assert_eq!(parse_pcm_sample_rate("audio/pcm;rate=0", 24_000), 24_000);
    }

    #[test]
    fn classify_server_json_error_normalizes_codes_and_preserves_gemini_message_signals() {
        let secret = "sk-secret-do-not-leak";
        let auth = classify_server_json_error(&json!({
            "code": 401,
            "status": "UNAUTHENTICATED",
            "message": format!("bad key {secret}")
        }));
        assert!(auth.to_string().contains("AUTH_ERROR"));
        assert!(!auth.to_string().contains(secret));

        let invalid_key_400 = classify_server_json_error(&json!({
            "code": 400,
            "status": "INVALID_ARGUMENT",
            "message": format!("API key not valid (invalid_api_key) {secret}")
        }));
        assert!(
            invalid_key_400.to_string().contains("AUTH_ERROR"),
            "expected AUTH_ERROR, got: {invalid_key_400}"
        );
        assert!(!invalid_key_400.to_string().contains(secret));

        let quota_429 = classify_server_json_error(&json!({
            "code": 429,
            "status": "RESOURCE_EXHAUSTED",
            "message": format!("insufficient_quota {secret}")
        }));
        assert!(
            quota_429.to_string().contains("INSUFFICIENT_QUOTA"),
            "expected INSUFFICIENT_QUOTA, got: {quota_429}"
        );
        assert!(!quota_429.to_string().contains(secret));

        let rate_limit = classify_server_json_error(&json!({
            "status": "RESOURCE_EXHAUSTED",
            "message": format!("slow down {secret}")
        }));
        assert!(rate_limit.to_string().contains("RATE_LIMITED"));
        assert!(!rate_limit.to_string().contains(secret));
    }

    #[test]
    fn pin_loopback_ws_target_preserves_host_header_and_path_query_for_ipv4_and_ipv6() {
        let base = vec![("x-test".into(), "1".into())];
        for (raw, ip, exp_url, exp_host) in [
            (
                "ws://localhost:8080/bidi?mode=pinned",
                "127.0.0.1",
                "ws://127.0.0.1:8080/bidi?mode=pinned",
                "localhost:8080",
            ),
            (
                "ws://localhost:80/v1/realtime?model=gpt",
                "::1",
                "ws://[::1]/v1/realtime?model=gpt",
                "localhost",
            ),
        ] {
            let parsed = Url::parse(raw).unwrap();
            let (url, headers) =
                pin_loopback_ws_target(&parsed, ip.parse().unwrap(), &base).unwrap();
            assert_eq!(url.as_str(), exp_url);
            assert_eq!(
                headers,
                vec![base[0].clone(), ("Host".into(), exp_host.into())]
            );
        }
    }
}
