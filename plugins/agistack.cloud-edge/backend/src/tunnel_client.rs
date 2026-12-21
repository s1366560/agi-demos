//! Outbound Desktop/Client reverse WebSocket tunnel client with SSRF-safe `connect_ws_pinned`,
//! 2-missed-`HeartbeatAck` watchdog, `auth_required` halt on 401/403, RFC 6455 Ping/Pong keepalive,
//! and least-privilege inbound command dispatch.

use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_cloud_edge_contracts::{DeviceKind, DeviceTunnelFrame};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_STEER,
};
use agistack_net_guard::{connect_ws_pinned, read_response_json_strict};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::binding_store::{
    build_net_guard_policy, to_ws_base, CloudBinding, MAX_CLOUD_JSON_BYTES,
};
use crate::cloud_client::{device_receipts, CloudEdgeClient};

const INITIAL_BACKOFF_MS: u64 = 500;
const MAX_BACKOFF_MS: u64 = 30_000;
const MAX_MISSED_HEARTBEAT_ACKS: u32 = 2;

pub(crate) enum TicketError {
    AuthRejected(String),
    Transient(String),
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
            .map(str::to_string)
            .ok_or_else(|| TicketError::Transient("ws ticket response missing 'ticket'".into()))
    }

    pub(crate) async fn run_tunnel_loop(self: Arc<Self>, binding: CloudBinding) {
        let mut backoff_ms = INITIAL_BACKOFF_MS;
        let mut attempt: u64 = 0;

        loop {
            self.set_tunnel_state("connecting");

            let ticket = match self.mint_cloud_ws_ticket(&binding).await {
                Ok(t) => t,
                Err(TicketError::AuthRejected(msg)) => {
                    self.enter_auth_required(msg, false).await;
                    tracing::warn!("cloud-edge tunnel halted in auth_required state (401/403)");
                    return;
                }
                Err(TicketError::Transient(msg)) => {
                    self.set_last_error(Some(msg));
                    self.set_tunnel_state("reconnecting");
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_millis(backoff_with_jitter(
                        backoff_ms, attempt,
                    )))
                    .await;
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
                    continue;
                }
            };

            let ws_url = format!(
                "{}/api/v1/p/{}/ws/device-tunnel?ticket={}",
                to_ws_base(&binding.cloud_url),
                crate::CLOUD_EDGE_PLUGIN_ID,
                ticket
            );
            let ws_policy =
                build_net_guard_policy(self.test_net_policy().as_ref(), Duration::from_secs(15));
            let ws_stream = match connect_ws_pinned(&ws_url, &[], &ws_policy).await {
                Ok((stream, _)) => stream,
                Err(err) => {
                    let msg = format!("tunnel connect failed: {err}");
                    if is_auth_rejection_text(&msg) {
                        self.enter_auth_required(msg, false).await;
                        tracing::warn!(
                            "cloud-edge tunnel websocket rejected with 401/403; halting retries"
                        );
                        return;
                    }
                    self.set_last_error(Some(msg));
                    self.set_tunnel_state("reconnecting");
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_millis(backoff_with_jitter(
                        backoff_ms, attempt,
                    )))
                    .await;
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
                    continue;
                }
            };

            let connected_at = Instant::now();
            self.set_tunnel_state("connected");
            self.set_last_error(None);

            let (mut ws_write, mut ws_read) = ws_stream.split();
            let (out_tx, mut out_rx) = mpsc::channel::<DeviceTunnelFrame>(128);

            let hello = DeviceTunnelFrame::DeviceHello {
                device_id: self.device_id(),
                device_name: self.device_name(),
                kind: if self.runtime_profile == "desktop" {
                    DeviceKind::Desktop
                } else {
                    DeviceKind::Headless
                },
                platform: std::env::consts::OS.to_string(),
                arch: std::env::consts::ARCH.to_string(),
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                capabilities: vec![
                    "local_agent".into(),
                    "task_receipts_v1".into(),
                    "local_tools".into(),
                    "tool_bridge_v1".into(),
                    "workspace".into(),
                ],
                workspaces: discover_local_workspaces(),
            };
            let _ = out_tx.send(hello).await;

            let hb_period = self.heartbeat_interval();
            let mut hb_interval = tokio::time::interval(hb_period);
            // Skip immediate tick at t=0 so the first Heartbeat fires after `hb_period`.
            hb_interval.tick().await;
            let mut missed_acks: u32 = 0;

            loop {
                tokio::select! {
                    _ = hb_interval.tick() => {
                        if missed_acks >= MAX_MISSED_HEARTBEAT_ACKS {
                            tracing::warn!(
                                missed_acks,
                                "cloud-edge tunnel missed HeartbeatAck watchdog threshold; closing and reconnecting"
                            );
                            let _ = ws_write.send(Message::Close(None)).await;
                            break;
                        }
                        missed_acks = missed_acks.saturating_add(1);
                        let active_tasks = self
                            .dispatched_task_sessions
                            .read()
                            .map(|g| g.len())
                            .unwrap_or(0);
                        let hb = DeviceTunnelFrame::Heartbeat {
                            device_id: self.device_id(),
                            active_tasks,
                            ts_ms: crate::device_registry::now_ms(),
                        };
                        if let Ok(text) = serde_json::to_string(&hb) {
                            if ws_write.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    outbound = out_rx.recv() => {
                        let Some(frame) = outbound else { break; };
                        if let Ok(text) = serde_json::to_string(&frame) {
                            if ws_write.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    inbound = ws_read.next() => {
                        let Some(Ok(msg)) = inbound else { break; };
                        match msg {
                            Message::Ping(payload) => {
                                if ws_write.send(Message::Pong(payload)).await.is_err() {
                                    break;
                                }
                            }
                            Message::Pong(_) => {}
                            Message::Close(_) => break,
                            Message::Text(text) => {
                                let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else {
                                    continue;
                                };
                                if matches!(frame, DeviceTunnelFrame::HeartbeatAck { .. }) {
                                    missed_acks = 0;
                                    continue;
                                }
                                self.handle_incoming_tunnel_frame(
                                    frame,
                                    out_tx.clone(),
                                    &binding.scope,
                                )
                                .await;
                            }
                            Message::Binary(_) | Message::Frame(_) => {}
                        }
                    }
                }
            }

            // Reset backoff ONLY if the connection remained healthy long enough to be considered stable.
            if connected_at.elapsed() >= self.stable_connection_duration() {
                backoff_ms = INITIAL_BACKOFF_MS;
                attempt = 0;
            } else {
                attempt = attempt.saturating_add(1);
            }

            self.set_tunnel_state("reconnecting");
            tokio::time::sleep(Duration::from_millis(backoff_with_jitter(
                backoff_ms, attempt,
            )))
            .await;
            backoff_ms = (backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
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
                self.start_device_task(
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
            DeviceTunnelFrame::TaskCancel { task_id } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&device_receipts::key(scope, &task_id)).cloned());
                if let Some(session_id) = sid {
                    let principal = self.inbound_execution_principal();
                    let _ = self
                        .host
                        .events_request(
                            &principal,
                            TOPIC_AGENT_CMD_CANCEL,
                            json!({ "session_id": session_id, "bypass_execution_router": true }),
                        )
                        .await;
                }
            }
            DeviceTunnelFrame::TaskSteer { task_id, message } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&device_receipts::key(scope, &task_id)).cloned());
                if let Some(session_id) = sid {
                    let principal = self.inbound_execution_principal();
                    let _ = self
                        .host
                        .events_request(
                            &principal,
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
            DeviceTunnelFrame::TaskApprovalResolve {
                task_id,
                call_id,
                decision,
            } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&device_receipts::key(scope, &task_id)).cloned());
                if let Some(session_id) = sid {
                    let principal = self.inbound_execution_principal();
                    let _ = self
                        .host
                        .events_request(
                            &principal,
                            TOPIC_AGENT_CMD_APPROVAL,
                            json!({
                                "session_id": session_id,
                                "call_id": call_id,
                                "decision": decision,
                                "bypass_execution_router": true,
                            }),
                        )
                        .await;
                }
            }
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
