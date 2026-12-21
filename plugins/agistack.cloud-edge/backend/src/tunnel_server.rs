//! Cloud-side full-duplex WebSocket device tunnel handler (`WS /device-tunnel`).

use agistack_cloud_edge_contracts::DeviceTunnelFrame;
use agistack_plugin_sdk::native::{journal::ScopedJournal, PluginWsSession, WsFrame};
use tokio::sync::mpsc;
use tokio::time::{timeout, Duration};
use uuid::Uuid;

use crate::device_registry::{now_ms, SharedDeviceRegistry, TunnelDeviceInfo};
use crate::task_dispatcher::SharedTaskDispatcher;

pub(crate) async fn handle_device_tunnel(
    session: PluginWsSession,
    devices: SharedDeviceRegistry,
    tasks: SharedTaskDispatcher,
    journal: Option<ScopedJournal>,
) {
    let principal = session.principal;
    let mut rx = session.stream;
    let mut tx_sink = session.sink;
    let connection_id = format!("conn-{}", Uuid::new_v4().simple());

    let (out_tx, mut out_rx) = mpsc::channel::<DeviceTunnelFrame>(128);
    let mut sender = Some(out_tx);
    let mut registered: Option<String> = None;
    let mut receipt_cursor = None;
    let hello_deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(hello_deadline);

    loop {
        let (frame, inbound) = tokio::select! {
            _ = &mut hello_deadline, if registered.is_none() => break,
            outbound = out_rx.recv() => {
                let Some(frame) = outbound else { break; };
                (frame, false)
            }
            inbound = rx.next_frame() => {
                let text = match inbound {
                    None | Some(WsFrame::Close) => break,
                    Some(WsFrame::Binary(_)) => continue,
                    Some(WsFrame::Text(text)) => text,
                };
                let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else {
                    continue;
                };
                (frame, true)
            }
        };
        let outbound = match frame {
            frame if !inbound => frame,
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
                // The registry owns the only sender after registration.
                // Removal or replacement wakes recv() on an idle tunnel.
                let Some(tx) = sender.take() else { break };
                receipt_cursor = capabilities
                    .iter()
                    .any(|c| c == "task_receipts_v1")
                    .then_some(0);
                let info = TunnelDeviceInfo {
                    device_id: device_id.clone(),
                    device_name,
                    kind,
                    platform,
                    arch,
                    app_version,
                    capabilities,
                    workspaces,
                };
                if devices
                    .register_tunnel_device(&principal, info, connection_id.clone(), tx)
                    .await
                    .is_err()
                {
                    break;
                }
                registered = Some(device_id.clone());
                DeviceTunnelFrame::HelloAck {
                    device_id,
                    server_time_ms: now_ms(),
                }
            }
            DeviceTunnelFrame::Heartbeat {
                device_id,
                active_tasks,
                ts_ms,
            } => {
                // A legacy client may tick once before sending its hello.
                let Some(id) = &registered else {
                    continue;
                };
                if id != &device_id
                    || !devices.record_heartbeat(&principal, id, &connection_id, active_tasks)
                {
                    break;
                }
                DeviceTunnelFrame::HeartbeatAck { ts_ms }
            }
            DeviceTunnelFrame::TaskAck { .. }
            | DeviceTunnelFrame::TaskWireFrame { .. }
            | DeviceTunnelFrame::TaskPaused { .. }
            | DeviceTunnelFrame::TaskCompleted { .. }
            | DeviceTunnelFrame::TaskFailed { .. } => {
                let (Some(journal), Some(id)) = (&journal, &registered) else {
                    continue;
                };
                if tasks
                    .apply_frame(&principal, journal, id, &connection_id, &frame)
                    .await
                    .is_err()
                {
                    tracing::warn!("could not persist device receipt");
                }
                continue;
            }
            _ => continue,
        };

        let Some(id) = &registered else {
            break;
        };
        if !devices.has_tunnel(&principal, id, Some(&connection_id)) {
            break;
        }
        let Ok(text) = serde_json::to_string(&outbound) else {
            break;
        };
        if !matches!(
            timeout(
                Duration::from_secs(15),
                tx_sink.send_frame(WsFrame::Text(text))
            )
            .await,
            Ok(Ok(()))
        ) {
            break;
        }
        if inbound {
            if let (Some(cursor), Some(journal)) = (&mut receipt_cursor, &journal) {
                if let Ok(next) = tasks
                    .query_pending(&principal, journal, id, &connection_id, *cursor)
                    .await
                {
                    *cursor = next;
                }
            }
        }
    }

    let _ = timeout(Duration::from_secs(1), tx_sink.send_frame(WsFrame::Close)).await;

    if let Some(device_id) = registered {
        devices
            .disconnect_tunnel(&principal, &device_id, &connection_id)
            .await;
    }
}
