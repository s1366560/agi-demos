//! Multiplexed Host Event Bus live Server-Sent Events (SSE) stream mounted at
//! `GET /api/v1/events/stream?topics=...`. A separate authenticated
//! `/ui/stream` exposes only a coalesced indication to reload UI assembly.
//!
//! Enforces fail-closed auth (Bearer / IPC / API key / single-use `?ticket=`),
//! `HOST_PERM_EVENTS_INSPECT` RBAC, `agistack.agent-runtime:read` on `wire.*`,
//! strict tenant isolation, recursive secret redaction (preserving token usage
//! telemetry), bounded non-blocking backpressure, immediate header flush, and
//! deterministic synchronous `EffectStack::dispose_sync()` teardown on drop.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use agistack_runtime::{
    redact_event_payload, topic_matches, EffectStack, EventEnvelope, HOST_PERM_EVENTS_INSPECT,
};
use axum::extract::{OriginalUri, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::Stream;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::contracts_host::EventStreamFrameDto;
use crate::state::{ApiState, WsAuthOutcome};

const MAX_SSE_TOPIC_PATTERNS: usize = 64;
const MAX_SSE_PATTERN_LEN: usize = 128;
const SSE_CHANNEL_CAPACITY: usize = 256;
const AGENT_READ_PERM: &str = "agistack.agent-runtime:read";

#[derive(Deserialize)]
pub struct EventsStreamQuery {
    #[serde(default)]
    pub topics: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub ticket: Option<String>,
}

fn validate_raw_topics_param(raw: &str) -> Result<(), String> {
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("topic pattern must not contain whitespace or control characters".into());
    }
    Ok(())
}

pub(crate) fn parse_topic_patterns(raw: Option<&str>) -> Result<Vec<String>, String> {
    let Some(raw) = raw else {
        return Ok(vec!["*".to_string()]);
    };
    validate_raw_topics_param(raw)?;
    if raw.is_empty() {
        return Ok(vec!["*".to_string()]);
    }
    let mut segment_count = 0usize;
    let mut patterns = Vec::new();
    for pat in raw.split(',') {
        segment_count += 1;
        if segment_count > MAX_SSE_TOPIC_PATTERNS {
            return Err(format!(
                "too many topic patterns (maximum {MAX_SSE_TOPIC_PATTERNS})"
            ));
        }
        if pat.is_empty() {
            return Err("topic pattern list must not contain empty segments".into());
        }
        if pat.len() > MAX_SSE_PATTERN_LEN {
            return Err(format!(
                "topic pattern exceeds maximum length of {MAX_SSE_PATTERN_LEN} characters"
            ));
        }
        if !patterns.iter().any(|existing| existing == pat) {
            patterns.push(pat.to_string());
        }
    }
    Ok(patterns)
}

pub(crate) fn parse_query_topic_patterns(
    topics: Option<&str>,
    topic: Option<&str>,
) -> Result<Vec<String>, String> {
    if let Some(raw) = topics {
        validate_raw_topics_param(raw)?;
    }
    if let Some(raw) = topic {
        validate_raw_topics_param(raw)?;
        if !raw.is_empty() {
            parse_topic_patterns(Some(raw))?;
        }
    }
    let chosen = topics
        .filter(|s| !s.is_empty())
        .or_else(|| topic.filter(|s| !s.is_empty()));
    parse_topic_patterns(chosen)
}

struct SseEventStream {
    sent_connected: bool,
    overflow: Arc<AtomicBool>,
    rx: mpsc::Receiver<EventStreamFrameDto>,
    effects: EffectStack,
}

impl Stream for SseEventStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Closing forces a reconnect and a new baseline instead of silently
        // losing lifecycle notifications behind slower inspector traffic.
        if self.overflow.load(Ordering::Acquire) {
            return Poll::Ready(None);
        }
        if !self.sent_connected {
            self.sent_connected = true;
            return Poll::Ready(Some(Ok(Event::default().comment("connected"))));
        }
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(item)) => {
                let id = item.seq.to_string();
                let ev = match Event::default().id(id).json_data(&item) {
                    Ok(ev) => ev,
                    Err(_) => Event::default().comment("serialization-error"),
                };
                Poll::Ready(Some(Ok(ev)))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseEventStream {
    fn drop(&mut self) {
        if !self.effects.dispose_sync() {
            let fx = self.effects.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    fx.dispose().await;
                });
            }
        }
    }
}

pub async fn stream_events(
    State(state): State<ApiState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Query(query): Query<EventsStreamQuery>,
) -> Response {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());

    let principal = match state.resolve_ws_principal(
        auth_hdr,
        ipc_hdr,
        api_key_hdr,
        query.ticket.as_deref(),
        uri.path(),
    ) {
        WsAuthOutcome::Authenticated(p) if p.auth_method != "none" => p,
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "missing or invalid credentials" })),
            )
                .into_response();
        }
    };

    let ui_only = uri.path() == "/api/v1/ui/stream";
    if ui_only {
        if query.topics.as_deref() != Some("host.ui.changed") || query.topic.is_some() {
            return StatusCode::FORBIDDEN.into_response();
        }
    } else if let Err(detail) = state
        .kernel
        .permissions()
        .check_principal_permission(&principal, HOST_PERM_EVENTS_INSPECT)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "permission": HOST_PERM_EVENTS_INSPECT,
                "detail": detail,
            })),
        )
            .into_response();
    }

    let patterns = match parse_query_topic_patterns(query.topics.as_deref(), query.topic.as_deref())
    {
        Ok(p) => Arc::new(p),
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response()
        }
    };

    let overflow = Arc::new(AtomicBool::new(false));
    let overflow_flag = overflow.clone();
    let capacity = if ui_only { 1 } else { SSE_CHANNEL_CAPACITY };
    let (tx, rx) = mpsc::channel::<EventStreamFrameDto>(capacity);
    let effects = EffectStack::new();
    let is_superadmin = principal.is_platform_superadmin();
    let caller_tenant = principal.tenant_id.clone();
    let tenant_scope = if is_superadmin {
        "*".to_string()
    } else {
        caller_tenant.clone()
    };
    let bus_pattern = if ui_only {
        "host.plugin.*".to_owned()
    } else if patterns.len() == 1 {
        patterns[0].clone()
    } else {
        "*".to_string()
    };
    let permissions = state.kernel.permissions().clone();
    let principal_for_cb = principal.clone();

    state.kernel.events().subscribe(
        "host.sse",
        bus_pattern,
        tenant_scope,
        Arc::new(move |env: EventEnvelope| {
            let tx_inner = tx.clone();
            let overflow = overflow_flag.clone();
            let pats = Arc::clone(&patterns);
            let perms = permissions.clone();
            let caller = principal_for_cb.clone();
            let tenant = caller_tenant.clone();
            Box::pin(async move {
                if !is_superadmin && env.tenant_id != tenant && env.tenant_id != "*" {
                    return;
                }
                if ui_only {
                    // Never forward inspector data, global sequence, or identifiers.
                    // A full one-element channel already signals a dirty snapshot.
                    if env.source_plugin == "host"
                        && matches!(
                            env.topic.as_str(),
                            "host.plugin.activated" | "host.plugin.deactivated"
                        )
                    {
                        let _ = tx_inner.try_send(EventStreamFrameDto {
                            seq: 0,
                            event_id: String::new(),
                            topic: "host.ui.changed".into(),
                            source_plugin: "host".into(),
                            tenant_id: tenant,
                            trace_id: String::new(),
                            timestamp_ms: 0,
                            payload: json!({}),
                        });
                    }
                    return;
                }
                if !pats.iter().any(|p| topic_matches(p, &env.topic)) {
                    return;
                }
                if env.topic.starts_with("wire.")
                    && !is_superadmin
                    && perms
                        .check_principal_permission(&caller, AGENT_READ_PERM)
                        .is_err()
                {
                    return;
                }
                let frame = EventStreamFrameDto {
                    seq: env.seq,
                    event_id: env.event_id,
                    topic: env.topic,
                    source_plugin: env.source_plugin,
                    tenant_id: env.tenant_id,
                    trace_id: env.trace_id,
                    timestamp_ms: env.timestamp_ms,
                    payload: redact_event_payload(&env.payload),
                };
                if let Err(mpsc::error::TrySendError::Full(_)) = tx_inner.try_send(frame) {
                    overflow.store(true, Ordering::Release);
                    tracing::warn!(
                        tenant = %tenant,
                        "closing slow SSE connection to refresh snapshot"
                    );
                }
            })
        }),
        &effects,
    );

    let stream = SseEventStream {
        sent_connected: false,
        overflow,
        rx,
        effects,
    };
    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

#[cfg(test)]
#[path = "routes_events_sse_tests.rs"]
mod tests;
