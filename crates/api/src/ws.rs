//! Multiplexed WebSocket RPC bridge streaming ONLY the 3 canonical frames:
//! `SessionEvent`, `StreamFrame`, and `Projection`.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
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
    if !state.authorize_request(
        auth_hdr,
        ipc_hdr,
        api_key_hdr,
        query.token.as_deref(),
        "/api/v1/ws",
    ) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state, query.session_id))
}

async fn handle_socket(socket: WebSocket, state: ApiState, initial_session: Option<String>) {
    let (mut sender, mut receiver) = socket.split();
    let subscribed = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    if let Some(sid) = initial_session {
        subscribed.lock().await.insert(sid);
    }

    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<ServerWireFrame>();

    let writer_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if sender.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    // Forward live HarnessEvents for subscribed sessions.
    let mut broadcast_rx = state.harness.subscribe();
    let sub_for_events = Arc::clone(&subscribed);
    let tx_for_events = out_tx.clone();
    let event_task = tokio::spawn(async move {
        while let Ok(ev) = broadcast_rx.recv().await {
            let sid = match &ev {
                agistack_harness::HarnessEvent::SessionEvent { session_id, .. }
                | agistack_harness::HarnessEvent::StreamFrame { session_id, .. }
                | agistack_harness::HarnessEvent::Projection { session_id, .. } => session_id,
            };
            let allowed = {
                let g = sub_for_events.lock().await;
                g.is_empty() || g.contains(sid)
            };
            if allowed {
                let _ = tx_for_events.send(ServerWireFrame::from(&ev));
            }
        }
    });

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
                if let Ok(snap) = state.harness.snapshot(&session_id).await {
                    let _ = out_tx.send(ServerWireFrame::Projection {
                        session_id,
                        snapshot: (&snap).into(),
                    });
                }
            }
            ClientWireCommand::SendMessage {
                session_id,
                message,
                preset_id,
                attachment_ids,
            } => {
                subscribed.lock().await.insert(session_id.clone());
                let harness = Arc::clone(&state.harness);
                let err_tx = out_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = harness
                        .send_message_with_attachments(
                            &session_id,
                            &message,
                            preset_id.as_deref(),
                            &attachment_ids,
                        )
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
                if let Err(err) = state.harness.steer_message(&session_id, &message).await {
                    let _ = out_tx.send(ServerWireFrame::Error {
                        message: err.to_string(),
                    });
                }
            }
            ClientWireCommand::Cancel { session_id } => {
                let _ = state.harness.cancel_session(&session_id).await;
            }
            ClientWireCommand::ResolveApproval {
                session_id,
                call_id,
                decision,
                text,
            } => {
                subscribed.lock().await.insert(session_id.clone());
                let parsed = match parse_approval_decision(&decision, text) {
                    Ok(d) => d,
                    Err(msg) => {
                        let _ = out_tx.send(ServerWireFrame::Error { message: msg });
                        continue;
                    }
                };
                let harness = Arc::clone(&state.harness);
                let err_tx = out_tx.clone();
                tokio::spawn(async move {
                    if let Err(err) = harness
                        .resolve_approval(&session_id, &call_id, parsed)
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

    event_task.abort();
    writer_task.abort();
}

pub(crate) fn parse_approval_decision(
    decision: &str,
    text: Option<String>,
) -> Result<agistack_harness::ApprovalDecision, String> {
    match decision.trim().to_ascii_lowercase().as_str() {
        "approve_once" => Ok(agistack_harness::ApprovalDecision::ApproveOnce),
        "approve_session" => Ok(agistack_harness::ApprovalDecision::ApproveSession),
        "deny" => Ok(agistack_harness::ApprovalDecision::Deny {
            reason: text
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "denied by user".into()),
        }),
        "answer" => Ok(agistack_harness::ApprovalDecision::Answer {
            text: text.unwrap_or_default(),
        }),
        other => Err(format!(
            "invalid approval decision '{other}' (expected approve_once|approve_session|deny|answer)"
        )),
    }
}
