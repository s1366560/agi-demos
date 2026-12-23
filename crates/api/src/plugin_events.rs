//! A user subscription is bound to a single activation, exact tenant and
//! declared publisher. Session checks run outside the publishing task.

use std::{collections::BTreeSet, convert::Infallible, sync::Arc, time::Duration};

use agistack_runtime::{
    redact_event_payload, topic_matches, EffectStack, EventEnvelope, EventPublishSpec,
    PrincipalContext,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
};
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{
    contracts_host::EventStreamFrameDto,
    routes_events_sse::{parse_query_topic_patterns, EventsStreamQuery},
    ApiState, WsAuthOutcome,
};

struct Subscription {
    state: ApiState,
    caller: PrincipalContext,
    plugin: String,
    generation: u64,
    rx: mpsc::Receiver<EventEnvelope>,
    effects: EffectStack,
    _sse_guard: Option<crate::metrics::SseConnectionGuard>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.effects.dispose_sync();
    }
}

impl Subscription {
    fn active(&mut self) -> bool {
        if self
            .state
            .kernel
            .context()
            .plugin_registry()
            .active_generation(&self.plugin)
            != Some(self.generation)
        {
            return false;
        }
        let p = &mut self.caller;
        if !self.state.has_current_membership(p) {
            return false;
        }
        p.permissions = self
            .state
            .kernel
            .permissions()
            .effective_permissions_for_role(&p.role);
        p.has_permission(&format!("{}:read", self.plugin))
    }

    fn can_publish(&self, topic: &str) -> bool {
        self.state
            .kernel
            .permissions()
            .check_plugin_capability(
                &self.plugin,
                &self.caller.tenant_id,
                &format!("event:publish:{topic}"),
            )
            .is_ok()
    }

    async fn sessions_allowed(&self, payload: &Value) -> bool {
        authorize_payload_sessions(&self.state, &self.caller, "host.client-sse", payload, false)
            .await
    }

    async fn next(mut self) -> Option<(Result<Event, Infallible>, Self)> {
        while self.active() {
            if self.state.shutdown.is_cancelled() {
                return None;
            }
            let shutdown = self.state.shutdown.clone();
            let event = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return None,
                res = tokio::time::timeout(Duration::from_secs(15), self.rx.recv()) => match res {
                    Ok(Some(event)) => event,
                    Ok(None) => return None,
                    Err(_) => return Some((Ok(Event::default().comment("keepalive")), self)),
                }
            };
            if !self.sessions_allowed(&event.payload).await {
                continue;
            }
            // Both the publishing grant and caller may have changed while queued.
            if !self.active() || !self.can_publish(&event.topic) {
                return None;
            }
            let frame = EventStreamFrameDto {
                seq: event.seq,
                event_id: event.event_id,
                topic: event.topic,
                source_plugin: event.source_plugin,
                tenant_id: event.tenant_id,
                trace_id: event.trace_id,
                timestamp_ms: event.timestamp_ms,
                payload: redact_event_payload(&event.payload),
            };
            return Some((
                Ok(Event::default()
                    .id(frame.seq.to_string())
                    .json_data(frame)
                    .ok()?),
                self,
            ));
        }
        None
    }
}

pub(crate) async fn authorize_payload_sessions(
    state: &ApiState,
    caller: &PrincipalContext,
    source_tag: &str,
    payload: &Value,
    allow_null_session_id: bool,
) -> bool {
    let mut ids = BTreeSet::new();
    if !collect_sessions_impl(payload, &mut ids, 0, allow_null_session_id) {
        return false;
    }
    for id in ids {
        let Some(agent_plugin) = state
            .kernel
            .primary_provider_for("capability:agent-runtime")
            .or_else(|| {
                state
                    .kernel
                    .events()
                    .handler_owner(state.kernel.scope(), "agent.command.authorize")
            })
        else {
            return false;
        };
        let read_perm = format!("{agent_plugin}:read");
        if state
            .kernel
            .permissions()
            .check_principal_permission(caller, &read_perm)
            .is_err()
            || crate::ws::validate_ws_session_id(id).is_err()
        {
            return false;
        }
        let request = EventEnvelope::new(
            "agent.command.authorize",
            source_tag,
            caller,
            json!({"session_id": id, "create_if_missing": false}),
        );
        let result = state
            .kernel
            .events()
            .request_to(&agent_plugin, request)
            .await;
        if !result
            .is_ok_and(|reply| reply["session_id"] == id && reply["tenant_id"] == caller.tenant_id)
        {
            return false;
        }
    }
    true
}

fn is_scalar_session_key(key: &str) -> bool {
    key == "session_id"
        || key.ends_with("_session_id")
        || key == "sessionId"
        || key.ends_with("SessionId")
}

fn is_plural_session_key(key: &str) -> bool {
    key == "session_ids"
        || key.ends_with("_session_ids")
        || key == "sessionIds"
        || key.ends_with("SessionIds")
}

fn collect_sessions_impl<'a>(
    v: &'a Value,
    ids: &mut BTreeSet<&'a str>,
    depth: usize,
    allow_null_session_id: bool,
) -> bool {
    if depth > 64 {
        return false;
    }
    match v {
        Value::Object(map) => map.iter().all(|(key, v)| {
            if is_scalar_session_key(key) {
                if allow_null_session_id && v.is_null() {
                    return true;
                }
                let Some(id) = v.as_str() else {
                    return false;
                };
                ids.insert(id);
                ids.len() <= 16
            } else if is_plural_session_key(key) {
                if allow_null_session_id && v.is_null() {
                    return true;
                }
                let Some(items) = v.as_array() else {
                    return false;
                };
                items.iter().all(|item| {
                    let Some(id) = item.as_str().filter(|s| !s.is_empty()) else {
                        return false;
                    };
                    ids.insert(id);
                    ids.len() <= 16
                })
            } else {
                collect_sessions_impl(v, ids, depth + 1, allow_null_session_id)
            }
        }),
        Value::Array(values) => values
            .iter()
            .all(|v| collect_sessions_impl(v, ids, depth + 1, allow_null_session_id)),
        _ => true,
    }
}

pub(crate) fn visible(specs: &[EventPublishSpec], topic: &str) -> bool {
    if topic.starts_with("wire.") {
        return false;
    }
    let mut matched = specs
        .iter()
        .filter(|s| topic_matches(&s.topic, topic))
        .peekable();
    matched.peek().is_some() && matched.all(|s| s.client_visible)
}

pub(crate) async fn stream(
    State(state): State<ApiState>,
    Path(plugin): Path<String>,
    headers: HeaderMap,
    Query(query): Query<EventsStreamQuery>,
) -> Result<Response, StatusCode> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let caller = match state.resolve_ws_principal(
        header("authorization"),
        header("x-agistack-ipc-secret"),
        header("x-api-key"),
        query.ticket.as_deref(),
        &format!("/api/v1/p/{plugin}/events/stream"),
    ) {
        WsAuthOutcome::Authenticated(p)
            if p.auth_method != "none" && p.tenant_id != "*" && !p.tenant_id.is_empty() =>
        {
            p
        }
        _ => return Err(StatusCode::UNAUTHORIZED),
    };
    if let Some(resp) = crate::governance::enforce_tenant_active(&state, &caller).await {
        return Ok(resp);
    }
    let patterns = parse_query_topic_patterns(query.topics.as_deref(), query.topic.as_deref())
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let generation = state
        .kernel
        .context()
        .plugin_registry()
        .active_generation(&plugin)
        .ok_or(StatusCode::NOT_FOUND)?;
    let specs = state
        .kernel
        .active_manifest(&plugin)
        .ok_or(StatusCode::NOT_FOUND)?
        .events
        .publishes;
    let (tx, rx) = mpsc::channel(256);
    let mut sub = Subscription {
        state,
        caller,
        plugin,
        generation,
        rx,
        effects: EffectStack::new(),
        _sse_guard: None,
    };
    if !sub.active()
        || !patterns.iter().all(|pattern| {
            !pattern.starts_with("wire.")
                && specs.iter().any(|s| {
                    if topic_matches(pattern, &s.topic) {
                        visible(&specs, &s.topic) && sub.can_publish(&s.topic)
                    } else {
                        topic_matches(&s.topic, pattern)
                            && visible(&specs, pattern)
                            && sub.can_publish(pattern)
                    }
                })
        })
    {
        return Err(StatusCode::FORBIDDEN);
    }
    sub._sse_guard = Some(sub.state.metrics.track_sse_connection());
    let kernel = &sub.state.kernel;
    kernel.events().subscribe_local_publisher(
        kernel.scope(),
        sub.plugin.clone(),
        sub.caller.tenant_id.clone(),
        Arc::new(move |event| {
            if visible(&specs, &event.topic)
                && patterns.iter().any(|p| topic_matches(p, &event.topic))
            {
                let _ = tx.try_send(event);
            }
            Box::pin(async {})
        }),
        &sub.effects,
    );
    let connected = stream::once(async { Ok(Event::default().comment("connected")) });
    let stream = connected.chain(stream::unfold(sub, Subscription::next));
    Ok((
        [("cache-control", "no-store"), ("x-accel-buffering", "no")],
        Sse::new(stream),
    )
        .into_response())
}

pub(crate) fn generation(state: &ApiState, plugin: &str) -> Option<String> {
    let seq = state
        .kernel
        .context()
        .plugin_registry()
        .active_generation(plugin)?;
    if state.deterministic_plugin_generations {
        let manifest = state.kernel.active_manifest(plugin)?;
        let artifact_material = state
            .plugin_manager
            .installed_artifact_digest(plugin)
            .unwrap_or_else(|| serde_json::to_string(&manifest).unwrap_or_default());
        let payload = format!(
            "{}\0{}\0{}",
            manifest.id, manifest.version, artifact_material
        );
        let digest = agistack_vault_auth::sha256_hex(payload.as_bytes());
        let short_digest = &digest[..16];
        return Some(format!("det-{}-{short_digest}", manifest.version));
    }
    static BOOT: std::sync::LazyLock<uuid::Uuid> = std::sync::LazyLock::new(uuid::Uuid::new_v4);
    Some(format!("{}-{seq}", *BOOT))
}

/// UI actions retain the authenticated principal and never impersonate a
/// backend publisher. Both the command and the publish grant must be live.
pub(crate) async fn publish(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    axum::Extension(caller): axum::Extension<PrincipalContext>,
    headers: HeaderMap,
    axum::Json(req): axum::Json<crate::contracts_host::PublishEventRequest>,
) -> Result<axum::Json<Value>, StatusCode> {
    headers
        .get("x-agistack-plugin-generation")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::PRECONDITION_REQUIRED)?;
    let active = || {
        !crate::dynamic_router::stale_activation(
            &state,
            &id,
            &caller,
            &headers,
            &std::collections::BTreeMap::new(),
        )
    };
    if !active() {
        return Err(StatusCode::CONFLICT);
    }
    let m = state
        .kernel
        .active_manifest(&id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let topic = req.topic.as_str();
    let permissions = state.kernel.permissions();
    let granted = |capability: &str| {
        permissions
            .check_plugin_capability(&id, &caller.tenant_id, capability)
            .is_ok()
    };
    let command =
        m.ui.commands
            .iter()
            .any(|cmd| cmd.event_topic.as_deref() == Some(topic));
    let slot = m.ui.slots.iter().any(|slot| {
        slot.action_event.as_deref() == Some(topic) && granted(&format!("ui:slot:{}", slot.slot))
    });
    if !(command || slot)
        || caller.tenant_id.is_empty()
        || caller.tenant_id == "*"
        || topic.is_empty()
        || topic.contains('*')
        || topic.starts_with("host.")
        || !req.payload.is_object()
        || !visible(&m.events.publishes, topic)
        || !m.events.publishes.iter().any(|spec| spec.topic == topic)
        || !granted(&format!("event:publish:{topic}"))
        || permissions
            .check_principal_permission(&caller, &format!("{id}:write"))
            .is_err()
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !active() {
        return Err(StatusCode::CONFLICT);
    }
    let delivered = state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            topic,
            format!("ui:{id}"),
            &caller,
            req.payload,
        ))
        .await;
    Ok(axum::Json(json!({"topic":topic, "delivered":delivered})))
}
