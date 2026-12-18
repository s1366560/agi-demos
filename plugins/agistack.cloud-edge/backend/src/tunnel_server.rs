//! Cloud-side full-duplex WebSocket device tunnel handler (`WS /device-tunnel`).

use agistack_cloud_edge_contracts::DeviceTunnelFrame;
use agistack_plugin_sdk::native::{PluginWsSession, WsFrame};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::device_registry::{now_ms, SharedDeviceRegistry};
use crate::task_dispatcher::SharedTaskDispatcher;

pub(crate) async fn handle_device_tunnel(
    session: PluginWsSession,
    devices: SharedDeviceRegistry,
    tasks: SharedTaskDispatcher,
) {
    let principal = session.principal.clone();
    let mut rx = session.stream;
    let mut tx_sink = session.sink;
    let connection_id = format!("conn-{}", Uuid::new_v4().simple());

    let (out_tx, mut out_rx) = mpsc::channel::<DeviceTunnelFrame>(128);
    let mut registered_device_id: Option<String> = None;

    loop {
        tokio::select! {
            outbound = out_rx.recv() => {
                let Some(frame) = outbound else {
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
                        if let DeviceTunnelFrame::TaskAck { task_id, .. }
                            | DeviceTunnelFrame::TaskCompleted { task_id, .. }
                            | DeviceTunnelFrame::TaskFailed { task_id, .. } = &frame
                        {
                            let Ok(Some(task)) = tasks.get_task(&principal, task_id) else {
                                continue;
                            };
                            if registered_device_id.as_deref() != Some(task.target_device_id.as_str()) {
                                continue;
                            }
                        }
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
                                if let Some(prev) = registered_device_id.replace(device_id.clone()) {
                                    if prev != device_id {
                                        devices.disconnect_tunnel(&principal, &prev, &connection_id).await;
                                    }
                                }
                                let _ = devices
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
                                        out_tx.clone(),
                                    )
                                    .await;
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
                                devices.record_heartbeat(&principal, &device_id, active_tasks);
                                let ack = DeviceTunnelFrame::HeartbeatAck { ts_ms };
                                if let Ok(ack_text) = serde_json::to_string(&ack) {
                                    let _ = tx_sink.send_frame(WsFrame::Text(ack_text)).await;
                                }
                            }
                            DeviceTunnelFrame::TaskAck {
                                task_id,
                                remote_session_id,
                            } => {
                                tasks
                                    .handle_task_ack(&principal, &task_id, remote_session_id)
                                    .await;
                            }
                            DeviceTunnelFrame::TaskCompleted {
                                task_id,
                                final_text,
                            } => {
                                tasks
                                    .handle_task_completed(&principal, &task_id, final_text)
                                    .await;
                            }
                            DeviceTunnelFrame::TaskFailed { task_id, error } => {
                                tasks.handle_task_failed(&principal, &task_id, error).await;
                            }
                            DeviceTunnelFrame::TaskWireFrame { .. } => {
                                // Wire frames from remote device are currently logged/acknowledged;
                                // clients subscribe via cloud_edge.task.updated SSE or GET /tasks/{id}.
                            }
                            _ => {}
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
