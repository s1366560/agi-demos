//! Desktop reverse tunnel client with SSRF-safe `connect_ws_pinned`,
//! verified `HelloAck` registration, exact-timestamp `HeartbeatAck` watchdog,
//! `auth_required` halt on 401/403, RFC 6455 Ping/Pong keepalive, and inbound dispatch.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use agistack_cloud_edge_contracts::{DeviceKind, DeviceTunnelFrame};
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_STEER;
use agistack_net_guard::{connect_ws_pinned, read_response_json_strict};
use agistack_plugin_sdk::native::PrincipalContext;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{timeout, timeout_at, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::binding_store::{build_net_guard_policy, CloudBinding, MAX_CLOUD_JSON_BYTES};
use crate::cloud_client::{device_receipts, CloudEdgeClient};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const INITIAL_BACKOFF_MS: u64 = 500;
const MAX_BACKOFF_MS: u64 = 30_000;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) enum TicketError {
    AuthRejected(String),
    Transient(String),
}

enum TunnelOpenError {
    AuthRejected(String),
    Transient(&'static str),
}

pub(crate) fn is_auth_rejection_text(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "http error: 401",
        "http error: 403",
        "401 unauthorized",
        "403 forbidden",
        "status code 401",
        "status code 403",
    ];
    PATTERNS.iter().any(|pat| {
        lower.match_indices(pat).any(|(idx, _)| {
            let after = idx + pat.len();
            !lower.as_bytes().get(after).is_some_and(u8::is_ascii_digit)
        })
    })
}

impl CloudEdgeClient {
    pub(crate) async fn mint_cloud_ws_ticket(
        &self,
        binding: &CloudBinding,
    ) -> Result<String, TicketError> {
        let url = format!("{}/api/v1/ws/ticket", binding.cloud_url);
        let (client, validated_url) = self
            .prepare_http(&url, Duration::from_secs(15))
            .await
            .map_err(|e| TicketError::Transient(format!("mint cloud ws ticket failed: {e}")))?;
        let resp = client
            .post(validated_url)
            .bearer_auth(&binding.token)
            .send()
            .await
            .map_err(|e| TicketError::Transient(format!("mint cloud ws ticket failed: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(TicketError::AuthRejected(format!(
                "cloud ws ticket rejected ({status})"
            )));
        }
        if !status.is_success() {
            return Err(TicketError::Transient(format!(
                "cloud ws ticket rejected ({status})"
            )));
        }
        let body: Value = read_response_json_strict(resp, MAX_CLOUD_JSON_BYTES)
            .await
            .map_err(|e| TicketError::Transient(format!("invalid ws ticket body: {e}")))?;
        body.get("ticket")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| TicketError::Transient("ws ticket response missing 'ticket'".into()))
    }

    async fn open_tunnel(&self, binding: &CloudBinding) -> Result<Socket, TunnelOpenError> {
        let ticket = match self.mint_cloud_ws_ticket(binding).await {
            Ok(t) => t,
            Err(TicketError::AuthRejected(msg)) => {
                return Err(TunnelOpenError::AuthRejected(msg));
            }
            Err(TicketError::Transient(_)) => {
                return Err(TunnelOpenError::Transient("cloud ticket unavailable"));
            }
        };

        let mut url = reqwest::Url::parse(&format!(
            "{}/api/v1/p/{}/ws/device-tunnel",
            binding.cloud_url,
            crate::CLOUD_EDGE_PLUGIN_ID
        ))
        .map_err(|_| TunnelOpenError::Transient("invalid tunnel address"))?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| TunnelOpenError::Transient("invalid tunnel address"))?;
        url.query_pairs_mut().append_pair("ticket", &ticket);

        let ws_policy =
            build_net_guard_policy(self.test_net_policy().as_ref(), Duration::from_secs(15));
        // Never propagate raw transport errors containing a single-use URL.
        let (mut socket, _) = match connect_ws_pinned(url.as_str(), &[], &ws_policy).await {
            Ok(conn) => conn,
            Err(err) => {
                if is_auth_rejection_text(&err.to_string()) {
                    return Err(TunnelOpenError::AuthRejected(
                        "tunnel websocket rejected (401/403)".into(),
                    ));
                }
                return Err(TunnelOpenError::Transient("tunnel upgrade failed"));
            }
        };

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
                "tool_bridge_v1".into(),
                "workspace".into(),
            ],
            workspaces: discover_local_workspaces(),
        };
        let text = serde_json::to_string(&hello)
            .map_err(|_| TunnelOpenError::Transient("invalid device hello"))?;
        socket
            .send(Message::Text(text))
            .await
            .map_err(|_| TunnelOpenError::Transient("device registration failed"))?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => {
                    if matches!(
                        serde_json::from_str(&text),
                        Ok(DeviceTunnelFrame::HelloAck { device_id: id, .. }) if id == device_id
                    ) {
                        return Ok(socket);
                    }
                    return Err(TunnelOpenError::Transient(
                        "device registration not confirmed",
                    ));
                }
                Some(Ok(Message::Ping(payload))) => {
                    if socket.send(Message::Pong(payload)).await.is_err() {
                        return Err(TunnelOpenError::Transient(
                            "device registration interrupted",
                        ));
                    }
                }
                Some(Ok(Message::Pong(_))) => continue,
                _ => {
                    return Err(TunnelOpenError::Transient(
                        "device registration interrupted",
                    ))
                }
            }
        }
    }

    pub(crate) async fn run_tunnel_loop(
        self: Arc<Self>,
        binding: CloudBinding,
        heartbeat: Duration,
    ) {
        let mut backoff_ms = INITIAL_BACKOFF_MS;
        let mut attempt: u64 = 0;

        loop {
            let error = match timeout(OPEN_TIMEOUT, self.open_tunnel(&binding)).await {
                Ok(Ok(socket)) => {
                    let connected_at = std::time::Instant::now();
                    self.set_tunnel_state("connected", None);
                    let reason = self.exchange(socket, &binding.scope, heartbeat).await;
                    // Reset backoff ONLY if the connection remained healthy long enough.
                    if connected_at.elapsed() >= self.stable_connection_duration() {
                        backoff_ms = INITIAL_BACKOFF_MS;
                        attempt = 0;
                    } else {
                        attempt = attempt.saturating_add(1);
                    }
                    reason
                }
                Ok(Err(TunnelOpenError::AuthRejected(msg))) => {
                    self.enter_auth_required(msg, false).await;
                    tracing::warn!("cloud-edge tunnel halted in auth_required state (401/403)");
                    return;
                }
                Ok(Err(TunnelOpenError::Transient(reason))) => {
                    attempt = attempt.saturating_add(1);
                    reason
                }
                Err(_) => {
                    attempt = attempt.saturating_add(1);
                    "device registration timeout"
                }
            };

            self.set_tunnel_state("reconnecting", Some(error.into()));
            tokio::time::sleep(Duration::from_millis(backoff_with_jitter(
                backoff_ms, attempt,
            )))
            .await;
            backoff_ms = (backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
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
                _ = tokio::time::sleep_until(deadline) => {
                    let _ = socket.send(Message::Close(None)).await;
                    return "device heartbeat timeout";
                }
                _ = ticks.tick() => {
                    let active_tasks = self
                        .dispatched_task_sessions
                        .read()
                        .map(|g| g.len())
                        .unwrap_or(0);
                    let ts_ms = crate::device_registry::now_ms();
                    if sent.len() == 3 {
                        sent.pop_front();
                    }
                    sent.push_back(ts_ms);
                    DeviceTunnelFrame::Heartbeat {
                        device_id: self.device_id(),
                        active_tasks,
                        ts_ms,
                    }
                }
                outbound = out_rx.recv() => {
                    let Some(frame) = outbound else { return "device channel closed"; };
                    frame
                }
                inbound = socket.next() => {
                    let text = match inbound {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Ping(payload))) => {
                            if !matches!(
                                timeout_at(deadline, socket.send(Message::Pong(payload))).await,
                                Ok(Ok(()))
                            ) {
                                return "device tunnel write failed";
                            }
                            continue;
                        }
                        Some(Ok(Message::Pong(_))) => continue,
                        _ => return "device tunnel interrupted",
                    };
                    let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else {
                        continue;
                    };
                    if let DeviceTunnelFrame::HeartbeatAck { ts_ms } = frame {
                        if let Some(index) = sent.iter().position(|ts| *ts == ts_ms) {
                            sent.drain(..=index);
                            deadline = Instant::now() + heartbeat * 3;
                        }
                    } else {
                        self.handle_incoming_tunnel_frame(frame, out_tx.clone(), scope)
                            .await;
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

    pub(crate) async fn handle_incoming_tunnel_frame(
        self: &Arc<Self>,
        frame: DeviceTunnelFrame,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
        scope: &str,
    ) {
        match frame {
            DeviceTunnelFrame::TaskReceiptQuery { task_id } => {
                if let Ok(Some(frame)) = self
                    .saved_receipt(&device_receipts::key(scope, &task_id), &task_id)
                    .await
                {
                    let _ = out_tx.try_send(frame);
                }
            }
            DeviceTunnelFrame::TaskDispatch {
                task_id,
                prompt,
                preset_id,
                workspace_hint,
                timeout_ms,
                ..
            } => {
                self.start_device_task_with_spec(
                    scope,
                    device_receipts::DeviceTaskSpec {
                        task_id,
                        prompt,
                        preset_id,
                        workspace_hint,
                        timeout_ms,
                    },
                    out_tx,
                )
                .await;
            }
            DeviceTunnelFrame::TaskCancel { task_id } => {
                self.cancel_device_task(scope, &task_id, out_tx).await;
            }
            DeviceTunnelFrame::TaskSteer { task_id, message } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&device_receipts::key(scope, &task_id)).cloned());
                if let Some(session_id) = sid {
                    let _ = self
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_STEER,
                            json!({
                                "session_id": session_id,
                                "message": message,
                                "bypass_execution_router": true,
                            }),
                        )
                        .await;
                }
            }
            DeviceTunnelFrame::ToolInvokeRequest {
                request_id,
                tool_name,
                arguments,
            } => {
                if !self.allow_remote_dispatch() {
                    let _ = out_tx.try_send(DeviceTunnelFrame::ToolInvokeResult {
                        request_id,
                        ok: false,
                        output: String::new(),
                        error: Some(
                            "remote tool invocation is disabled by local device policy".into(),
                        ),
                    });
                    return;
                }
                let trimmed = tool_name.trim();
                if trimmed.is_empty()
                    || !trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
                {
                    let _ = out_tx.try_send(DeviceTunnelFrame::ToolInvokeResult {
                        request_id,
                        ok: false,
                        output: String::new(),
                        error: Some("invalid remote tool name".into()),
                    });
                    return;
                }
                let client = Arc::clone(self);
                let topic = format!("tools.invoke.{trimmed}");
                tokio::spawn(async move {
                    let principal = client.inbound_execution_principal();
                    let resp = match client
                        .host
                        .events_request(&principal, &topic, json!({ "arguments": arguments }))
                        .await
                    {
                        Ok(val) => {
                            let output = val
                                .get("output")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| val.to_string());
                            DeviceTunnelFrame::ToolInvokeResult {
                                request_id,
                                ok: true,
                                output,
                                error: None,
                            }
                        }
                        Err(e) => DeviceTunnelFrame::ToolInvokeResult {
                            request_id,
                            ok: false,
                            output: String::new(),
                            error: Some(e.to_string()),
                        },
                    };
                    let _ = out_tx.send(resp).await;
                });
            }
            // Approval is local to the device until an authenticated
            // challenge and acknowledgement are both available on the wire.
            DeviceTunnelFrame::TaskApprovalResolve { .. } => {}
            _ => {}
        }
    }
}

fn discover_local_workspaces() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(ws) = std::env::var("AGISTACK_WORKSPACE_ROOT") {
        let trimmed = ws.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if out.is_empty() {
        if let Ok(cwd) = std::env::current_dir() {
            out.push(cwd.to_string_lossy().to_string());
        }
    }
    out
}

/// Deterministic bounded jitter (+0%..+20%) to spread reconnect storms without reducing backoff floor.
fn backoff_with_jitter(base_ms: u64, attempt: u64) -> u64 {
    let jitter_pct = attempt.wrapping_mul(37) % 21;
    let delta = base_ms.saturating_mul(jitter_pct) / 100;
    base_ms.saturating_add(delta).min(MAX_BACKOFF_MS)
}
