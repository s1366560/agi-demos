//! WebSocket PTY bridge streaming live terminal output + scrollback over
//! `GET /api/v1/terminals/{id}/ws`.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;

use crate::contracts_dev::{TerminalClientFrame, TerminalServerFrame};
use crate::state::ApiState;

#[derive(Deserialize)]
pub struct TerminalWsQuery {
    #[serde(default)]
    pub token: Option<String>,
}

pub async fn terminal_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<ApiState>,
    Path(terminal_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<TerminalWsQuery>,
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
        "/api/v1/terminals/ws",
    ) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(mgr) = state.terminals.clone() else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    let Some((scrollback, rx)) = mgr.subscribe(&terminal_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ws.on_upgrade(move |socket| handle_terminal_socket(socket, mgr, terminal_id, scrollback, rx))
}

async fn handle_terminal_socket(
    socket: WebSocket,
    mgr: agistack_harness::TerminalManager,
    terminal_id: String,
    scrollback: Vec<u8>,
    mut rx: tokio::sync::broadcast::Receiver<Vec<u8>>,
) {
    let (mut sender, mut receiver) = socket.split();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<TerminalServerFrame>();

    if !scrollback.is_empty() {
        let _ = out_tx.send(TerminalServerFrame::Output {
            data: String::from_utf8_lossy(&scrollback).into_owned(),
        });
    }

    let writer_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if sender.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let tx_output = out_tx.clone();
    let reader_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(chunk) => {
                    let _ = tx_output.send(TerminalServerFrame::Output {
                        data: String::from_utf8_lossy(&chunk).into_owned(),
                    });
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    let _ = tx_output.send(TerminalServerFrame::Exit {
                        message: "terminal closed".into(),
                    });
                    break;
                }
            }
        }
    });

    while let Some(Ok(msg)) = receiver.next().await {
        let Message::Text(text) = msg else {
            continue;
        };
        if let Ok(frame) = serde_json::from_str::<TerminalClientFrame>(&text) {
            match frame {
                TerminalClientFrame::Input { data } => {
                    if let Err(err) = mgr.write_input(&terminal_id, data.as_bytes()) {
                        let _ = out_tx.send(TerminalServerFrame::Exit {
                            message: err.to_string(),
                        });
                        break;
                    }
                }
                TerminalClientFrame::Resize { cols, rows } => {
                    let _ = mgr.resize(&terminal_id, cols, rows);
                }
            }
        }
    }

    reader_task.abort();
    writer_task.abort();
}
