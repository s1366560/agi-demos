//! Transport-agnostic PTY WebSocket handler registered through ScopedHostApi.
use std::sync::Arc;
use std::time::Duration;

use agistack_contracts::{TerminalClientFrame, TerminalServerFrame};
use agistack_dev_workspace_contracts::DEV_WORKSPACE_PLUGIN_ID;
use agistack_plugin_sdk::native::{
    PluginWsSession, RouteAuthMode, RuntimeResult, ScopedHostApi, WsFrame,
};
use tokio::sync::broadcast::error::RecvError;

use crate::{terminals::TerminalPool, DesktopPort, TerminalPort};

pub(crate) fn register_terminal_ws_route<P: DesktopPort>(
    host: &ScopedHostApi,
    terminals: TerminalPool<P>,
) -> RuntimeResult<()> {
    let api = host.clone();
    host.ws_register(
        "/terminals/{id}",
        RouteAuthMode::Required,
        Some(format!("{DEV_WORKSPACE_PLUGIN_ID}:exec")),
        Arc::new(move |mut session: PluginWsSession| {
            let pool = terminals.clone();
            let api = api.clone();
            Box::pin(async move {
                bridge(&mut session, &pool, &api).await;
                let _ = session.sink.close().await;
            })
        }),
    )?;
    Ok(())
}

async fn bridge<P: DesktopPort>(
    session: &mut PluginWsSession,
    pool: &TerminalPool<P>,
    api: &ScopedHostApi,
) {
    let tid = session.param("id").unwrap_or("").to_owned();
    let sid = session.query_param("session_id").map(str::to_owned);
    let Ok(Some((tm, scrollback, mut rx, mut lifetime))) = pool
        .with_group(api, &session.principal, sid.as_deref(), |tm, lifetime| {
            tm.subscribe(&tid)
                .map(|(buffer, rx)| (tm.clone(), buffer, rx, lifetime))
        })
        .await
    else {
        return;
    };
    let connected = async {
        let mut decoder = OutputDecoder::default();
        if !scrollback.is_empty() && !write(session, decoder.output(scrollback)).await {
            return;
        }
        // Revalidate long-lived streams even when the PTY is silent. A lost grant
        // must disconnect the client without killing unrelated processes.
        let period = Duration::from_secs(5);
        let mut check = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = check.tick() => {
                    let status = pool.with_group(api, &session.principal, sid.as_deref(), |tm, _| {
                        tm.list().into_iter().find(|item| item.terminal_id == tid).map(|item| item.alive)
                    }).await;
                    if !matches!(status, Ok(Some(true))) {
                        if matches!(status, Ok(Some(false))) {
                            write(session, TerminalServerFrame::Exit { message: "Shell exited".into() }).await;
                        }
                        return;
                    }
                }
                chunk = rx.recv() => match chunk {
                    Ok(bytes) => {
                        if !write(session, decoder.output(bytes)).await {
                            return;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        // Reconnection replaces the screen with a fresh replay.
                        return;
                    }
                    Err(RecvError::Closed) => return,
                },
                frame = session.stream.next_frame() => {
                    let raw = match frame {
                        Some(WsFrame::Text(raw)) => raw,
                        Some(WsFrame::Binary(_)) => continue,
                        Some(WsFrame::Close) | None => return,
                    };
                    let result = match serde_json::from_str::<TerminalClientFrame>(&raw) {
                        Ok(TerminalClientFrame::Input { data }) => tm.write_input(&tid, data.as_bytes()),
                        Ok(TerminalClientFrame::Resize { cols, rows }) => {
                            let Ok((cols,rows)) = crate::adapter::terminal_size(api,&session.principal,Some(cols),Some(rows)).await else { return; };
                            tm.resize(&tid, cols, rows)
                        },
                        Err(_) => continue,
                    };
                    if result.is_err() {
                        return;
                    }
                }
            }
        }
    };
    tokio::select! {
        biased;
        _ = lifetime.changed() => {},
        _ = connected => {},
    }
}

async fn write(session: &mut PluginWsSession, frame: TerminalServerFrame) -> bool {
    let Ok(text) = serde_json::to_string(&frame) else {
        return false;
    };
    session.sink.send_frame(WsFrame::Text(text)).await.is_ok()
}

/// PTY reads can split a UTF-8 character, including at the replay/live boundary.
#[derive(Default)]
struct OutputDecoder(Vec<u8>);

impl OutputDecoder {
    fn output(&mut self, chunk: Vec<u8>) -> TerminalServerFrame {
        let bytes = if self.0.is_empty() {
            chunk
        } else {
            self.0.extend_from_slice(&chunk);
            std::mem::take(&mut self.0)
        };
        let mut data = String::new();
        let mut remaining = bytes.as_slice();
        while !remaining.is_empty() {
            match std::str::from_utf8(remaining) {
                Ok(text) => {
                    data.push_str(text);
                    break;
                }
                Err(err) => {
                    let (prefix, rest) = remaining.split_at(err.valid_up_to());
                    data.push_str(&String::from_utf8_lossy(prefix));
                    if let Some(invalid) = err.error_len() {
                        data.push(char::REPLACEMENT_CHARACTER);
                        remaining = &rest[invalid..];
                    } else {
                        self.0.extend_from_slice(rest);
                        break;
                    }
                }
            }
        }
        TerminalServerFrame::Output { data }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_and_live_chunks_share_a_decoder() {
        let mut decoder = OutputDecoder::default();
        let bytes = "hello 终端".as_bytes();
        let first = decoder.output(bytes[..8].to_vec());
        let second = decoder.output(bytes[8..].to_vec());
        assert_eq!(
            first,
            TerminalServerFrame::Output {
                data: "hello ".into()
            }
        );
        assert_eq!(
            second,
            TerminalServerFrame::Output {
                data: "终端".into()
            }
        );
    }
}
