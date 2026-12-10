//! Pure Host Multiplexed WebSocket RPC bridge streaming strictly the 3 canonical
//! frames (`session_event`, `stream_frame`, `projection`, plus terminal `error`)
//! over `HostEventBus` with strict tenant isolation and zero business coupling.

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_runtime::{EffectStack, EventEnvelope, PrincipalContext};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;

use crate::contracts::{ClientWireCommand, ServerWireFrame};
use crate::state::ApiState;

#[derive(Deserialize)]
pub struct WsQuery {
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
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
    let Some(principal) = state.resolve_principal(
        auth_hdr,
        ipc_hdr,
        api_key_hdr,
        query.token.as_deref(),
        "/api/v1/ws",
    ) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    ws.on_upgrade(move |socket| handle_socket(socket, state, principal, query.session_id))
}

async fn handle_socket(
    socket: WebSocket,
    state: ApiState,
    principal: PrincipalContext,
    initial_session: Option<String>,
) {
    let (mut sender, mut receiver) = socket.split();
    let subscribed = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    if let Some(sid) = initial_session {
        subscribed.lock().await.insert(sid);
    }

    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<ServerWireFrame>();
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(json_text) = serde_json::to_string(&frame) {
                if sender.send(Message::Text(json_text.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    // Subscribe on HostEventBus strictly scoped to this principal's tenant_id.
    let conn_effects = EffectStack::new();
    {
        let sub_for_events = Arc::clone(&subscribed);
        let tx_for_events = out_tx.clone();
        state.kernel.events().subscribe(
            "host.ws",
            "wire.*",
            principal.tenant_id.clone(),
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
                                g.is_empty() || g.contains(id)
                            }
                            None => true,
                        };
                        if allowed {
                            let _ = tx.send(frame);
                        }
                    }
                })
            }),
            &conn_effects,
        );
    }

    while let Some(Ok(msg)) = receiver.next().await {
        let Message::Text(text) = msg else {
            continue;
        };
        let cmd: ClientWireCommand = match serde_json::from_str(&text) {
            Ok(c) => c,
            Err(err) => {
                let _ = out_tx.send(ServerWireFrame::Error {
                    message: format!("invalid wire command: {err}"),
                });
                continue;
            }
        };

        match cmd {
            ClientWireCommand::Subscribe { session_id } => {
                subscribed.lock().await.insert(session_id.clone());
                let res = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.snapshot",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id }),
                    ))
                    .await;
                if let Ok(val) = res {
                    if let Ok(frame) = serde_json::from_value::<ServerWireFrame>(val) {
                        let _ = out_tx.send(frame);
                    }
                }
            }
            ClientWireCommand::SendMessage {
                session_id,
                message,
                preset_id,
                attachment_ids,
            } => {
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
                        let _ = err_tx.send(ServerWireFrame::Error {
                            message: err.to_string(),
                        });
                    }
                });
            }
            ClientWireCommand::Steer {
                session_id,
                message,
            } => {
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
                    let _ = out_tx.send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                }
            }
            ClientWireCommand::Cancel { session_id } => {
                let _ = state
                    .kernel
                    .events()
                    .request(EventEnvelope::new(
                        "agent.command.cancel",
                        "host.ws",
                        &principal,
                        json!({ "session_id": session_id }),
                    ))
                    .await;
            }
            ClientWireCommand::ResolveApproval {
                session_id,
                call_id,
                decision,
                text,
            } => {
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
                        let _ = err_tx.send(ServerWireFrame::Error {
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
