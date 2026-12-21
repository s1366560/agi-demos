//! Cloud-side full-duplex WebSocket device tunnel handler (`WS /device-tunnel`).

use agistack_cloud_edge_contracts::DeviceTunnelFrame;
use agistack_plugin_sdk::native::{PluginWsSession, WsFrame};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::device_registry::{now_ms, SharedDeviceRegistry};
use crate::task_dispatcher::SharedTaskDispatcher;

pub(crate) async fn handle_device_tunnel(
    session: PluginWsSession,
    devices: SharedDeviceRegistry,
    tasks: SharedTaskDispatcher,
    journal: Option<agistack_plugin_sdk::native::journal::ScopedJournal>,
) {
    let principal = session.principal.clone();
    let mut rx = session.stream;
    let mut tx_sink = session.sink;
    let connection_id = format!("conn-{}", Uuid::new_v4().simple());
    let mut close_token = CancellationToken::new();
    let mut out_rx: Option<mpsc::Receiver<DeviceTunnelFrame>> = None;
    let mut registered_device_id: Option<String> = None;
    let mut receipt_cursor = None;

    loop {
        tokio::select! {
            biased;
            _ = close_token.cancelled() => {
                let _ = tx_sink.send_frame(WsFrame::Close).await;
                break;
            }
            outbound = async {
                match out_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(frame) = outbound else {
                    let _ = tx_sink.send_frame(WsFrame::Close).await;
                    break;
                };
                if let Ok(text) = serde_json::to_string(&frame) {
                    if tx_sink.send_frame(WsFrame::Text(text)).await.is_err() {
                        break;
                    }
                }
            }
            inbound = rx.next_frame() => {
                let Some(ws_frame) = inbound else {
                    break;
                };
                match ws_frame {
                    WsFrame::Close => break,
                    WsFrame::Binary(_) => {}
                    WsFrame::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else {
                            continue;
                        };
                        let sync = matches!(
                            frame,
                            DeviceTunnelFrame::DeviceHello { .. }
                                | DeviceTunnelFrame::Heartbeat { .. }
                        );
                        match frame {
                            DeviceTunnelFrame::DeviceHello {
                                device_id,
                                device_name,
                                kind,
                                platform,
                                arch,
                                app_version,
                                capabilities,
                                workspaces,
                            } => {
                                if device_id.trim().is_empty() {
                                    let _ = tx_sink.send_frame(WsFrame::Close).await;
                                    break;
                                }
                                receipt_cursor = capabilities
                                    .iter()
                                    .any(|c| c == "task_receipts_v1")
                                    .then_some(0);
                                if let Some(prev) = registered_device_id.replace(device_id.clone()) {
                                    if prev != device_id {
                                        devices
                                            .disconnect_tunnel(&principal, &prev, &connection_id)
                                            .await;
                                    }
                                }
                                let (next_tx, next_rx) = mpsc::channel::<DeviceTunnelFrame>(128);
                                let next_token = CancellationToken::new();
                                out_rx = Some(next_rx);
                                close_token = next_token.clone();
                                if devices
                                    .register_tunnel_device(
                                        &principal,
                                        crate::device_registry::TunnelDeviceInfo {
                                            device_id: device_id.clone(),
                                            device_name,
                                            kind,
                                            platform,
                                            arch,
                                            app_version,
                                            capabilities,
                                            workspaces,
                                        },
                                        connection_id.clone(),
                                        next_tx,
                                        next_token,
                                    )
                                    .await
                                    .is_err()
                                {
                                    let _ = tx_sink.send_frame(WsFrame::Close).await;
                                    break;
                                }
                                let ack = DeviceTunnelFrame::HelloAck {
                                    device_id,
                                    server_time_ms: now_ms(),
                                };
                                if let Ok(ack_text) = serde_json::to_string(&ack) {
                                    let _ = tx_sink.send_frame(WsFrame::Text(ack_text)).await;
                                }
                            }
                            DeviceTunnelFrame::Heartbeat {
                                device_id,
                                active_tasks,
                                ts_ms,
                            } => {
                                if registered_device_id.as_ref() != Some(&device_id)
                                    || !devices.has_tunnel(
                                        &principal,
                                        &device_id,
                                        Some(&connection_id),
                                    )
                                {
                                    let _ = tx_sink.send_frame(WsFrame::Close).await;
                                    break;
                                }
                                devices.record_heartbeat(&principal, &device_id, active_tasks);
                                let ack = DeviceTunnelFrame::HeartbeatAck { ts_ms };
                                if let Ok(ack_text) = serde_json::to_string(&ack) {
                                    let _ = tx_sink.send_frame(WsFrame::Text(ack_text)).await;
                                }
                            }
                            DeviceTunnelFrame::TaskAck { .. }
                            | DeviceTunnelFrame::TaskWireFrame { .. }
                            | DeviceTunnelFrame::TaskPaused { .. }
                            | DeviceTunnelFrame::TaskCompleted { .. }
                            | DeviceTunnelFrame::TaskFailed { .. } => {
                                let (Some(journal), Some(id)) = (&journal, &registered_device_id)
                                else {
                                    continue;
                                };
                                if tasks
                                    .apply_frame(&principal, journal, id, &connection_id, &frame)
                                    .await
                                    .is_err()
                                {
                                    tracing::warn!("could not persist device receipt");
                                }
                            }
                            _ => {}
                        }
                        if sync {
                            if let (Some(cursor), Some(journal), Some(id)) =
                                (&mut receipt_cursor, &journal, &registered_device_id)
                            {
                                if let Ok(next) = tasks
                                    .query_pending(&principal, journal, id, &connection_id, *cursor)
                                    .await
                                {
                                    *cursor = next;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(device_id) = registered_device_id {
        devices
            .disconnect_tunnel(&principal, &device_id, &connection_id)
            .await;
    }
}
