//! Multiplexed Host Event Bus live Server-Sent Events (SSE) stream mounted at
//! `GET /api/v1/events/stream?topics=...`. A separate authenticated
//! `/ui/stream` exposes only a coalesced indication to reload UI assembly.
//!
//! Enforces fail-closed auth (Bearer / IPC / API key / single-use `?ticket=`),
//! `HOST_PERM_EVENTS_INSPECT` RBAC, live membership/permission recheck on every
//! event and keepalive, strict tenant & per-session authorization, `wire.*`
//! blocking for non-superadmin callers, `metadata_only_topics` payload stripping,
//! recursive secret redaction, bounded non-blocking backpressure, immediate
//! header flush, and deterministic synchronous `EffectStack::dispose_sync()` on drop.

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    redact_event_payload, topic_matches, EffectStack, EventEnvelope, PrincipalContext,
    HOST_PERM_EVENTS_INSPECT,
};
use axum::extract::{OriginalUri, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::contracts_host::EventStreamFrameDto;
use crate::state::{ApiState, WsAuthOutcome};

const MAX_SSE_TOPIC_PATTERNS: usize = 64;
const MAX_SSE_PATTERN_LEN: usize = 128;
const SSE_CHANNEL_CAPACITY: usize = 256;

#[derive(Deserialize)]
pub struct EventsStreamQuery {
    #[serde(default)]
    pub topics: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub ticket: Option<String>,
    #[serde(default)]
    pub last_event_id: Option<String>,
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

struct SseStreamState {
    state: ApiState,
    caller: PrincipalContext,
    is_superadmin: bool,
    ui_only: bool,
    last_seq: Option<u64>,
    overflow: Arc<AtomicBool>,
    rx: mpsc::Receiver<EventEnvelope>,
    effects: EffectStack,
    _sse_guard: crate::metrics::SseConnectionGuard,
}

impl Drop for SseStreamState {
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

impl SseStreamState {
    fn is_still_authorized(&mut self) -> bool {
        if !self.state.has_current_membership(&self.caller) {
            return false;
        }
        if matches!(self.caller.auth_method.as_str(), "jwt" | "api_key") {
            self.caller.permissions = self
                .state
                .kernel
                .permissions()
                .effective_permissions_for_role(&self.caller.role);
        }
        self.ui_only
            || self.is_superadmin
            || self
                .state
                .kernel
                .permissions()
                .check_principal_permission(&self.caller, HOST_PERM_EVENTS_INSPECT)
                .is_ok()
    }

    fn manifest_client_visible(&self, env: &EventEnvelope) -> bool {
        if self.is_superadmin
            || matches!(self.caller.role.as_str(), "owner" | "admin")
            || env.source_plugin == "host"
        {
            return true;
        }
        self.state
            .kernel
            .active_manifest(&env.source_plugin)
            .is_some_and(|m| crate::plugin_events::visible(&m.events.publishes, &env.topic))
    }

    async fn next(mut self) -> Option<(Result<Event, Infallible>, Self)> {
        loop {
            if self.state.shutdown.is_cancelled() {
                return None;
            }
            if !self.ui_only && self.overflow.load(Ordering::Acquire) {
                return None;
            }
            if !self.is_still_authorized() {
                return None;
            }
            let shutdown = self.state.shutdown.clone();
            let env = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return None,
                res = tokio::time::timeout(Duration::from_secs(15), self.rx.recv()) => match res {
                    Ok(Some(env)) => env,
                    Ok(None) => return None,
                    Err(_) => {
                        if !self.is_still_authorized() {
                            return None;
                        }
                        return Some((Ok(Event::default().comment("keepalive")), self));
                    }
                }
            };
            if !self.ui_only && self.overflow.load(Ordering::Acquire) {
                return None;
            }
            if !self.is_still_authorized() {
                return None;
            }
            if self.ui_only {
                let frame = EventStreamFrameDto {
                    seq: 0,
                    event_id: String::new(),
                    topic: "host.ui.changed".into(),
                    source_plugin: "host".into(),
                    tenant_id: self.caller.tenant_id.clone(),
                    trace_id: String::new(),
                    timestamp_ms: 0,
                    payload: json!({}),
                };
                let ev = Event::default()
                    .id("0")
                    .json_data(&frame)
                    .unwrap_or_else(|_| Event::default().comment("serialization-error"));
                return Some((Ok(ev), self));
            }
            if self.last_seq.is_some_and(|floor| env.seq <= floor) {
                continue;
            }
            if !self.is_superadmin {
                if env.topic.starts_with("wire.") || !self.manifest_client_visible(&env) {
                    continue;
                }
                let allow_null = env.source_plugin == "host";
                if !crate::plugin_events::authorize_payload_sessions(
                    &self.state,
                    &self.caller,
                    "host.sse",
                    &env.payload,
                    allow_null,
                )
                .await
                {
                    continue;
                }
                if !self.is_still_authorized() {
                    return None;
                }
            }
            let payload = if self.state.kernel.events().is_metadata_only(&env) {
                json!({ "redacted": true, "reason": "metadata_only" })
            } else {
                redact_event_payload(&env.payload)
            };
            let frame = EventStreamFrameDto {
                seq: env.seq,
                event_id: env.event_id,
                topic: env.topic,
                source_plugin: env.source_plugin,
                tenant_id: env.tenant_id,
                trace_id: env.trace_id,
                timestamp_ms: env.timestamp_ms,
                payload,
            };
            let id = frame.seq.to_string();
            let ev = Event::default()
                .id(id)
                .json_data(&frame)
                .unwrap_or_else(|_| Event::default().comment("serialization-error"));
            return Some((Ok(ev), self));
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

    if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
        return resp;
    }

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

    let is_superadmin = principal.is_platform_superadmin();
    if !ui_only && !is_superadmin && patterns.iter().any(|p| p.starts_with("wire.")) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "wire.* subscriptions require /api/v1/ws",
            })),
        )
            .into_response();
    }

    let overflow = Arc::new(AtomicBool::new(false));
    let overflow_flag = overflow.clone();
    let capacity = if ui_only { 1 } else { SSE_CHANNEL_CAPACITY };
    let (tx, rx) = mpsc::channel::<EventEnvelope>(capacity);
    let effects = EffectStack::new();
    let caller_tenant = principal.tenant_id.clone();
    let tenant_scope = if is_superadmin {
        "*".to_string()
    } else {
        caller_tenant.clone()
    };
    let bus_pattern = if ui_only {
        "host.*".to_owned()
    } else if patterns.len() == 1 {
        patterns[0].clone()
    } else {
        "*".to_string()
    };

    state.kernel.events().subscribe(
        "host.sse",
        bus_pattern,
        tenant_scope,
        Arc::new(move |env: EventEnvelope| {
            let tx_inner = tx.clone();
            let overflow = overflow_flag.clone();
            let pats = Arc::clone(&patterns);
            let tenant = caller_tenant.clone();
            Box::pin(async move {
                let is_host_lifecycle = env.source_plugin == "host"
                    && matches!(
                        env.topic.as_str(),
                        "host.plugin.activated" | "host.plugin.deactivated" | "host.ui.changed"
                    );
                if !is_superadmin
                    && env.tenant_id != tenant
                    && !(env.tenant_id == "*" && is_host_lifecycle)
                {
                    return;
                }
                if ui_only {
                    // Never forward inspector data, global sequence, or identifiers.
                    // A full one-element channel already signals a dirty snapshot.
                    if is_host_lifecycle {
                        let _ = tx_inner.try_send(env);
                    }
                    return;
                }
                if !pats.iter().any(|p| topic_matches(p, &env.topic)) {
                    return;
                }
                if !is_superadmin && env.topic.starts_with("wire.") {
                    return;
                }
                if let Err(mpsc::error::TrySendError::Full(_)) = tx_inner.try_send(env) {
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

    let last_seq = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .or(query.last_event_id.as_deref())
        .and_then(|raw| raw.trim().parse::<u64>().ok());

    let _sse_guard = state.metrics.track_sse_connection();
    let stream_state = SseStreamState {
        state,
        caller: principal,
        is_superadmin,
        ui_only,
        last_seq,
        overflow,
        rx,
        effects,
        _sse_guard,
    };
    let connected =
        stream::once(async { Ok::<Event, Infallible>(Event::default().comment("connected")) });
    let events = stream::unfold(stream_state, SseStreamState::next);
    let mut response = Sse::new(connected.chain(events)).into_response();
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

#[cfg(test)]
#[path = "routes_events_sse_policy_tests.rs"]
mod policy_tests;
