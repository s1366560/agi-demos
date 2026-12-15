//! Transport-agnostic PTY WebSocket handler for `agistack.dev-workspace`
//! registered exclusively through `ScopedHostApi::ws_register` (zero Axum coupling).

use std::sync::Arc;

use crate::TerminalPort;
use agistack_plugin_sdk::native::{
    PluginWsSession, RouteAuthMode, RuntimeResult, ScopedHostApi, WsFrame,
};
use serde_json::{json, Value};

use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;

pub fn register_terminal_ws_route(
    host: &ScopedHostApi,
    terminals: impl TerminalPort,
) -> RuntimeResult<()> {
    host.ws_register(
        "/terminals/{id}",
        RouteAuthMode::Required,
        Some(format!("{DEV_WORKSPACE_PLUGIN_ID}:exec")),
        Arc::new(move |mut session: PluginWsSession| {
            let tm = terminals.clone();
            Box::pin(async move {
                let tid = session.param("id").unwrap_or("").to_string();
                let Some((scrollback, mut rx)) = tm.subscribe(&tid) else {
                    let _ = session.sink.close().await;
                    return;
                };
                if !scrollback.is_empty() {
                    let text = String::from_utf8_lossy(&scrollback).into_owned();
                    let _ = session
                        .sink
                        .send_frame(WsFrame::Text(
                            json!({ "type": "output", "data": text }).to_string(),
                        ))
                        .await;
                }
                let mut sink = session.sink;
                let mut stream = session.stream;
                let tid_writer = tid.clone();
                let writer = tokio::spawn(async move {
                    loop {
                        match rx.recv().await {
                            Ok(chunk) => {
                                let text = String::from_utf8_lossy(&chunk).into_owned();
                                if sink
                                    .send_frame(WsFrame::Text(
                                        json!({ "type": "output", "data": text }).to_string(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    terminal_id = %tid_writer,
                                    skipped,
                                    "PTY output lagged; skipped chunks and continuing WebSocket stream"
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    let _ = sink.close().await;
                });

                while let Some(frame) = stream.next_frame().await {
                    match frame {
                        WsFrame::Text(raw) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                                match v.get("type").and_then(Value::as_str) {
                                    Some("input") => {
                                        if let Some(data) = v.get("data").and_then(Value::as_str) {
                                            let _ = tm.write_input(&tid, data.as_bytes());
                                        }
                                    }
                                    Some("resize") => {
                                        let cols =
                                            v.get("cols").and_then(Value::as_u64).unwrap_or(100)
                                                as u16;
                                        let rows =
                                            v.get("rows").and_then(Value::as_u64).unwrap_or(28)
                                                as u16;
                                        let _ = tm.resize(&tid, cols, rows);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        WsFrame::Close => break,
                        WsFrame::Binary(_) => {}
                    }
                }
                writer.abort();
                let _ = writer.await;
            })
        }),
    )?;
    Ok(())
}
