//! Desktop reverse tunnel. A WebSocket upgrade only creates the transport.
//! Registration requires a matching HelloAck and continuing heartbeat replies.

use super::*;
use std::collections::VecDeque;
use tokio::time::{timeout, timeout_at, Instant, MissedTickBehavior};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const INITIAL_RETRY: Duration = Duration::from_millis(500);
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

impl CloudEdgeClient {
    pub(super) fn set_tunnel_state(&self, state: &'static str, error: Option<&'static str>) {
        *self.tunnel_state.write().unwrap_or_else(|e| e.into_inner()) = (state, error);
    }

    async fn open_tunnel(&self, binding: &CloudBinding) -> Result<Socket, &'static str> {
        let ticket = self
            .http
            .post(format!("{}/api/v1/ws/ticket", binding.cloud_url))
            .bearer_auth(&binding.token)
            .send()
            .await
            .map_err(|_| "cloud ticket unavailable")?;
        if !ticket.status().is_success() {
            return Err("cloud ticket rejected");
        }
        let ticket = ticket
            .json::<Value>()
            .await
            .map_err(|_| "invalid cloud ticket")?;
        let ticket = ticket["ticket"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("missing cloud ticket")?;
        let mut url = reqwest::Url::parse(&format!(
            "{}/api/v1/p/{}/ws/device-tunnel",
            binding.cloud_url,
            crate::CLOUD_EDGE_PLUGIN_ID
        ))
        .map_err(|_| "invalid tunnel address")?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| "invalid tunnel address")?;
        url.query_pairs_mut().append_pair("ticket", ticket);
        // Never propagate raw transport errors containing a single-use URL.
        let (mut socket, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .map_err(|_| "tunnel upgrade failed")?;
        let device_id = self.device_id();
        let hello = DeviceTunnelFrame::DeviceHello {
            device_id: device_id.clone(),
            device_name: self.device_name(),
            kind: if self.runtime_profile == "desktop" {
                DeviceKind::Desktop
            } else {
                DeviceKind::Headless
            },
            platform: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            capabilities: vec![
                "local_agent".into(),
                "task_receipts_v1".into(),
                "local_tools".into(),
                "workspace".into(),
            ],
            workspaces: Vec::new(),
        };
        let text = serde_json::to_string(&hello).map_err(|_| "invalid device hello")?;
        socket
            .send(Message::Text(text))
            .await
            .map_err(|_| "device registration failed")?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    if matches!(serde_json::from_str(&text), Ok(DeviceTunnelFrame::HelloAck { device_id: id, .. }) if id == device_id)
                    {
                        return Ok(socket);
                    }
                    return Err("device registration not confirmed");
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return Err("device registration interrupted"),
            }
        }
    }

    pub(super) async fn run_tunnel_loop(
        self: Arc<Self>,
        binding: CloudBinding,
        heartbeat: Duration,
    ) {
        let mut retry = INITIAL_RETRY;
        loop {
            let error = match timeout(OPEN_TIMEOUT, self.open_tunnel(&binding)).await {
                Ok(Ok(socket)) => {
                    retry = INITIAL_RETRY;
                    self.set_tunnel_state("connected", None);
                    self.exchange(socket, &binding.scope, heartbeat).await
                }
                Ok(Err(reason)) => reason,
                Err(_) => "device registration timeout",
            };
            self.set_tunnel_state("reconnecting", Some(error));
            tokio::time::sleep(retry).await;
            retry = (retry * 2).min(Duration::from_secs(15));
        }
    }

    async fn exchange(
        self: &Arc<Self>,
        mut socket: Socket,
        scope: &str,
        heartbeat: Duration,
    ) -> &'static str {
        let (out_tx, mut out_rx) = mpsc::channel::<DeviceTunnelFrame>(128);
        let mut ticks = tokio::time::interval(heartbeat);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut sent = VecDeque::new();
        let mut deadline = Instant::now() + heartbeat * 3;
        loop {
            let frame = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return "device heartbeat timeout",
                _ = ticks.tick() => {
                    let active_tasks = self.dispatched_task_sessions.read().map(|g| g.len()).unwrap_or(0);
                    let ts_ms = crate::device_registry::now_ms();
                    if sent.len() == 3 {
                        sent.pop_front();
                    }
                    sent.push_back(ts_ms);
                    DeviceTunnelFrame::Heartbeat { device_id: self.device_id(), active_tasks, ts_ms }
                }
                outbound = out_rx.recv() => {
                    let Some(frame) = outbound else { return "device channel closed"; };
                    frame
                }
                inbound = socket.next() => {
                    let text = match inbound {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        _ => return "device tunnel interrupted",
                    };
                    let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else { continue; };
                    if let DeviceTunnelFrame::HeartbeatAck { ts_ms } = frame {
                        if let Some(index) = sent.iter().position(|ts| *ts == ts_ms) {
                            sent.drain(..=index);
                            deadline = Instant::now() + heartbeat * 3;
                        }
                    } else {
                        self.handle_incoming_tunnel_frame(frame, out_tx.clone(), scope).await;
                    }
                    continue;
                }
            };
            let Ok(text) = serde_json::to_string(&frame) else {
                return "invalid device message";
            };
            if !matches!(
                timeout_at(deadline, socket.send(Message::Text(text))).await,
                Ok(Ok(()))
            ) {
                return "device tunnel write failed";
            }
        }
    }
}
