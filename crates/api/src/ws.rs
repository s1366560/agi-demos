//! Pure Host Multiplexed WebSocket RPC bridge streaming strictly the 3 canonical
//! frames (`session_event`, `stream_frame`, `projection`, plus terminal `error`)
//! over `HostEventBus` with strict tenant isolation and zero business coupling.

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

use crate::contracts::{ClientWireCommand, ServerWireFrame};
use crate::contracts_host::WsTicketResponse;
use crate::state::{ApiState, WsAuthOutcome};

#[derive(Deserialize)]
pub struct WsQuery {
    #[serde(default)]
    pub ticket: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Mint a single-use, 30-second CSPRNG WebSocket ticket bound to the authenticated principal.
///
/// Mounted under `auth_guard` at `POST /api/v1/ws/ticket` with `Cache-Control: no-store`.
/// Rejects anonymous (`auth_method == "none"`) principals with `401 Unauthorized`.
pub async fn mint_ws_ticket(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> impl IntoResponse {
    if principal.auth_method == "none" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    }
    match state.ws_tickets.issue(principal) {
        Ok((ticket, expires_in_secs)) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(WsTicketResponse {
                ticket,
                expires_in_secs,
            }),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "failed to mint websocket ticket" })),
        )
            .into_response(),
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<ApiState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
) -> impl IntoResponse {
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
        "/api/v1/ws",
    ) {
        WsAuthOutcome::Authenticated(p) => p,
        WsAuthOutcome::InvalidTicket | WsAuthOutcome::Unauthenticated => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "missing or invalid credentials" })),
            )
                .into_response();
        }
    };
    ws.on_upgrade(move |socket| handle_socket(socket, state, principal, query.session_id))
}

const WS_OUTBOX_CAPACITY: usize = 512;
const WS_PING_INTERVAL_SECS: u64 = 25;
const AGENT_READ_PERM: &str = "agistack.agent-runtime:read";
const AGENT_WRITE_PERM: &str = "agistack.agent-runtime:write";

fn require_ws_perm(
    state: &ApiState,
    principal: &PrincipalContext,
    permission: &str,
    out_tx: &tokio::sync::mpsc::Sender<ServerWireFrame>,
) -> bool {
    if principal.is_platform_superadmin() {
        return true;
    }
    if let Err(reason) = state
        .kernel
        .permissions()
        .check_principal_permission(principal, permission)
    {
        let _ = out_tx.try_send(ServerWireFrame::Error {
            message: format!("forbidden ({permission}): {reason}"),
        });
        return false;
    }
    true
}

fn validate_ws_session_id(raw: &str, out_tx: &tokio::sync::mpsc::Sender<ServerWireFrame>) -> bool {
    if raw.is_empty() || raw != raw.trim() || raw.chars().any(char::is_control) {
        let _ = out_tx.try_send(ServerWireFrame::Error {
            message: "session_id must not be empty, contain control characters, or have leading/trailing whitespace".to_string(),
        });
        return false;
    }
    true
}

async fn subscribe_session(
    state: &ApiState,
    principal: &PrincipalContext,
    subscribed: &Arc<Mutex<BTreeSet<String>>>,
    out_tx: &tokio::sync::mpsc::Sender<ServerWireFrame>,
    session_id: String,
) {
    if !validate_ws_session_id(&session_id, out_tx) {
        return;
    }
    if !require_ws_perm(state, principal, AGENT_READ_PERM, out_tx) {
        return;
    }
    match state
        .kernel
        .events()
        .request(EventEnvelope::new(
            "agent.command.snapshot",
            "host.ws",
            principal,
            json!({ "session_id": session_id }),
        ))
        .await
    {
        Ok(val) => {
            subscribed.lock().await.insert(session_id);
            if let Ok(frame) = serde_json::from_value::<ServerWireFrame>(val) {
                let _ = out_tx.try_send(frame);
            }
        }
        Err(err) => {
            let _ = out_tx.try_send(ServerWireFrame::Error {
                message: err.to_string(),
            });
        }
    }
}

async fn handle_socket(
    socket: WebSocket,
    state: ApiState,
    principal: PrincipalContext,
    initial_session: Option<String>,
) {
    let (mut sender, mut receiver) = socket.split();
    let subscribed = Arc::new(Mutex::new(BTreeSet::<String>::new()));

    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<ServerWireFrame>(WS_OUTBOX_CAPACITY);
    let writer_task = tokio::spawn(async move {
        let mut ping_interval =
            tokio::time::interval(std::time::Duration::from_secs(WS_PING_INTERVAL_SECS));
        ping_interval.tick().await;
        loop {
            tokio::select! {
                maybe_frame = out_rx.recv() => {
                    let Some(frame) = maybe_frame else { break; };
                    if let Ok(json_text) = serde_json::to_string(&frame) {
                        if sender.send(Message::Text(json_text.into())).await.is_err() {
                            break;
                        }
                    }
                }
                _ = ping_interval.tick() => {
                    if sender.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Subscribe on HostEventBus strictly scoped to this principal's tenant_id
    // (platform superadmins observe "*" gated by explicit authorized `subscribed` IDs).
    let conn_effects = EffectStack::new();
    {
        let sub_for_events = Arc::clone(&subscribed);
        let tx_for_events = out_tx.clone();
        let require_explicit_sub = state.require_auth;
        let tenant_scope = if principal.is_platform_superadmin() {
            "*".to_string()
        } else {
            principal.tenant_id.clone()
        };
        state.kernel.events().subscribe(
            "host.ws",
            "wire.*",
            tenant_scope,
            Arc::new(move |env: EventEnvelope| {
                let sub = Arc::clone(&sub_for_events);
                let tx = tx_for_events.clone();
                Box::pin(async move {
                    if let Ok(frame) = serde_json::from_value::<ServerWireFrame>(env.payload) {
                        let sid = match &frame {
                            ServerWireFrame::SessionEvent { session_id, .. }
                            | ServerWireFrame::StreamFrame { session_id, .. }
                            | ServerWireFrame::Projection { session_id, .. } => Some(session_id),
                            ServerWireFrame::Error { .. } => None,
                        };
                        let allowed = match sid {
                            Some(id) => {
                                let g = sub.lock().await;
                                if require_explicit_sub {
                                    g.contains(id)
                                } else {
                                    g.is_empty() || g.contains(id)
                                }
                            }
                            None => true,
                        };
                        if allowed {
                            if let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) =
                                tx.try_send(frame)
                            {
                                tracing::warn!(
                                    "dropping WS wire frame for slow consumer (outbox full)"
                                );
                            }
                        }
                    }
                })
            }),
            &conn_effects,
        );
    }

    if let Some(sid) = initial_session {
        subscribe_session(&state, &principal, &subscribed, &out_tx, sid).await;
    }

    while let Some(Ok(msg)) = receiver.next().await {
        let Message::Text(text) = msg else {
            continue;
        };
        let cmd: ClientWireCommand = match serde_json::from_str(&text) {
            Ok(c) => c,
            Err(err) => {
                let _ = out_tx.try_send(ServerWireFrame::Error {
                    message: format!("invalid wire command: {err}"),
                });
                continue;
            }
        };

        match cmd {
            ClientWireCommand::Subscribe { session_id } => {
                subscribe_session(&state, &principal, &subscribed, &out_tx, session_id).await;
            }
            ClientWireCommand::SendMessage {
                session_id,
                message,
                preset_id,
                attachment_ids,
            } => {
                if !validate_ws_session_id(&session_id, &out_tx) {
                    continue;
                }
                if !require_ws_perm(&state, &principal, AGENT_WRITE_PERM, &out_tx) {
                    continue;
                }
                if let Err(err) = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.authorize",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id, "create_if_missing": true }),
                    ))
                    .await
                {
                    let _ = out_tx.try_send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                    continue;
                }
                subscribed.lock().await.insert(session_id.clone());
                let events = state.kernel.events().clone();
                let p = principal.clone();
                let err_tx = out_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = events
                        .request(EventEnvelope::new(
                            "agent.command.send_message",
                            "host.ws",
                            &p,
                            json!({
                                "session_id": session_id,
                                "message": message,
                                "preset_id": preset_id,
                                "attachment_ids": attachment_ids,
                            }),
                        ))
                        .await
                    {
                        let _ = err_tx.try_send(ServerWireFrame::Error {
                            message: err.to_string(),
                        });
                    }
                });
            }
            ClientWireCommand::Steer {
                session_id,
                message,
            } => {
                if !validate_ws_session_id(&session_id, &out_tx) {
                    continue;
                }
                if !require_ws_perm(&state, &principal, AGENT_WRITE_PERM, &out_tx) {
                    continue;
                }
                if let Err(err) = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.steer",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id, "message": message }),
                    ))
                    .await
                {
                    let _ = out_tx.try_send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                }
            }
            ClientWireCommand::Cancel { session_id } => {
                if !validate_ws_session_id(&session_id, &out_tx) {
                    continue;
                }
                if !require_ws_perm(&state, &principal, AGENT_WRITE_PERM, &out_tx) {
                    continue;
                }
                if let Err(err) = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.cancel",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id }),
                    ))
                    .await
                {
                    let _ = out_tx.try_send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                }
            }
            ClientWireCommand::ResolveApproval {
                session_id,
                call_id,
                decision,
                text,
            } => {
                if !validate_ws_session_id(&session_id, &out_tx) {
                    continue;
                }
                if !require_ws_perm(&state, &principal, AGENT_WRITE_PERM, &out_tx) {
                    continue;
                }
                if let Err(err) = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.authorize",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id, "create_if_missing": false }),
                    ))
                    .await
                {
                    let _ = out_tx.try_send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                    continue;
                }
                subscribed.lock().await.insert(session_id.clone());
                let events = state.kernel.events().clone();
                let p = principal.clone();
                let err_tx = out_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = events
                        .request(EventEnvelope::new(
                            "agent.command.resolve_approval",
                            "host.ws",
                            &p,
                            json!({
                                "session_id": session_id,
                                "call_id": call_id,
                                "decision": decision,
                                "text": text,
                            }),
                        ))
                        .await
                    {
                        let _ = err_tx.try_send(ServerWireFrame::Error {
                            message: err.to_string(),
                        });
                    }
                });
            }
        }
    }

    conn_effects.dispose().await;
    writer_task.abort();
}
