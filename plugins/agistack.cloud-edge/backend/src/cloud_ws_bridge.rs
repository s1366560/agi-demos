//! Real-time canonical `ServerWireFrame` WebSocket bridge for Desktop -> Cloud sessions (`F1.4a`).
//!
//! Opens an authenticated pinned WebSocket connection to Cloud `/api/v1/ws?ticket=...`,
//! dispatches `ClientWireCommand::SendMessage`, rewrites every incoming `ServerWireFrame`
//! (both outer `session_id` and inner `Projection.snapshot.session_id`) to `local_session_id`,
//! and publishes canonical serialized frames onto `wire.*` while persisting a terminal proxy receipt.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_contracts::{
    ClientWireCommand, ContentBlockDto, ServerWireFrame, SessionEventPayloadDto, StreamFrameDto,
};
use agistack_harness::event_contracts::{
    TOPIC_WIRE_ERROR, TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_net_guard::connect_ws_pinned;
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::binding_store::{build_net_guard_policy, to_ws_base, CloudBinding};
use crate::cloud_client::CloudEdgeClient;

const STORAGE_PROXY_RECEIPT_PREFIX: &str = "proxy_receipts/";

pub(crate) struct ActiveWsBridge {
    pub id: u64,
    pub cancel: CancellationToken,
}

struct BridgeCleanupGuard {
    bridges: Arc<RwLock<BTreeMap<String, ActiveWsBridge>>>,
    key: String,
    id: u64,
}

impl Drop for BridgeCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.bridges.write() {
            if guard.get(&self.key).is_some_and(|b| b.id == self.id) {
                guard.remove(&self.key);
            }
        }
    }
}

struct SyncTurnOutcome {
    turn: u32,
    steps_executed: u32,
    reason: String,
    final_text: String,
    error: Option<String>,
}

struct CancelOnDrop {
    token: CancellationToken,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProxyTurnReceipt {
    pub operation_id: String,
    pub remote_session_id: String,
    pub local_session_id: String,
    pub status: String,
    #[serde(default)]
    pub final_text: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Rewrite a canonical [`ServerWireFrame`] from Cloud's `remote_session_id` to Desktop's
/// `local_session_id`, including the inner `Projection.snapshot.session_id` and matching
/// error `operation_id`, and return the canonical `wire.*` bus topic.
pub(crate) fn rewrite_wire_frame(
    mut frame: ServerWireFrame,
    local_session_id: &str,
    bridge_op: &str,
    local_op: Option<&str>,
) -> (&'static str, ServerWireFrame) {
    match &mut frame {
        ServerWireFrame::SessionEvent { session_id, .. } => {
            *session_id = local_session_id.to_string();
            (TOPIC_WIRE_SESSION_EVENT, frame)
        }
        ServerWireFrame::StreamFrame { session_id, .. } => {
            *session_id = local_session_id.to_string();
            (TOPIC_WIRE_STREAM_FRAME, frame)
        }
        ServerWireFrame::Projection {
            session_id,
            snapshot,
        } => {
            *session_id = local_session_id.to_string();
            snapshot.session_id = local_session_id.to_string();
            (TOPIC_WIRE_PROJECTION, frame)
        }
        ServerWireFrame::Error {
            session_id,
            operation_id,
            failure,
            ..
        } => {
            *session_id = Some(local_session_id.to_string());
            if let Some(loc) = local_op {
                if operation_id.as_deref() == Some(bridge_op) {
                    *operation_id = Some(loc.to_string());
                }
                if let Some(info) = failure.as_mut() {
                    if info.operation_id.as_deref() == Some(bridge_op) {
                        info.operation_id = Some(loc.to_string());
                    }
                }
            }
            (TOPIC_WIRE_ERROR, frame)
        }
    }
}

fn frame_matches_session(frame: &ServerWireFrame, remote_session_id: &str) -> bool {
    match frame {
        ServerWireFrame::SessionEvent { session_id, .. }
        | ServerWireFrame::StreamFrame { session_id, .. }
        | ServerWireFrame::Projection { session_id, .. } => session_id == remote_session_id,
        ServerWireFrame::Error { session_id, .. } => {
            session_id.as_deref().is_none_or(|s| s == remote_session_id)
        }
    }
}

fn proxy_receipt_key(op_id: &str) -> String {
    format!("{STORAGE_PROXY_RECEIPT_PREFIX}{op_id}")
}

pub(crate) struct WsTurnDispatchParams<'a> {
    pub principal: &'a PrincipalContext,
    pub binding: &'a CloudBinding,
    pub local_session_id: &'a str,
    pub remote_session_id: &'a str,
    pub local_operation_id: Option<&'a str>,
    pub remote_op: Option<&'a str>,
    pub message: &'a str,
    pub preset_id: Option<&'a str>,
}

impl CloudEdgeClient {
    pub(crate) async fn load_proxy_receipt(
        &self,
        tenant_id: &str,
        op_id: &str,
    ) -> Option<ProxyTurnReceipt> {
        let val = self
            .host
            .storage_get(tenant_id, &proxy_receipt_key(op_id))
            .await
            .ok()??;
        serde_json::from_value(val).ok()
    }

    async fn save_proxy_receipt(&self, tenant_id: &str, receipt: &ProxyTurnReceipt) {
        if let Ok(val) = serde_json::to_value(receipt) {
            let _ = self
                .host
                .storage_set(tenant_id, &proxy_receipt_key(&receipt.operation_id), val)
                .await;
        }
    }

    /// Connect to Cloud `/api/v1/ws?ticket=...`, dispatch `ClientWireCommand::SendMessage`
    /// directly (Cloud auto-creates/subscribes the session on `SendMessage`), spawn the
    /// real-time canonical `ServerWireFrame` relay task, and either return immediately with
    /// non-blocking `accepted` status (`local_operation_id.is_some()`) or await completion for
    /// legacy synchronous `POST /sessions/{id}/messages` callers (`local_operation_id.is_none()`).
    pub(crate) async fn dispatch_cloud_turn_over_ws(
        &self,
        params: WsTurnDispatchParams<'_>,
    ) -> RuntimeResult<Value> {
        let ticket = match self.mint_cloud_ws_ticket(params.binding).await {
            Ok(t) => t,
            Err(crate::tunnel_client::TicketError::AuthRejected(m)) => {
                self.enter_auth_required(m.clone(), true).await;
                return Err(RuntimeError::Other(m));
            }
            Err(crate::tunnel_client::TicketError::Transient(m)) => {
                return Err(RuntimeError::Other(m));
            }
        };

        let ws_url = format!(
            "{}/api/v1/ws?ticket={ticket}",
            to_ws_base(&params.binding.cloud_url)
        );
        let ws_policy =
            build_net_guard_policy(self.test_net_policy().as_ref(), Duration::from_secs(15));
        let (ws_stream, _) = match connect_ws_pinned(&ws_url, &[], &ws_policy).await {
            Ok(conn) => conn,
            Err(e) => {
                let msg = format!("cloud ws bridge connect failed: {e}");
                if crate::tunnel_client::is_auth_rejection_text(&msg) {
                    self.enter_auth_required(msg.clone(), true).await;
                }
                return Err(RuntimeError::Other(msg));
            }
        };

        let (mut ws_write, mut ws_read) = ws_stream.split();

        let op_id = params
            .remote_op
            .map(str::to_string)
            .unwrap_or_else(|| format!("edge-ws-{}", uuid::Uuid::new_v4().simple()));
        let send_cmd = ClientWireCommand::SendMessage {
            operation_id: Some(op_id.clone()),
            session_id: params.remote_session_id.to_string(),
            message: params.message.to_string(),
            preset_id: params.preset_id.map(str::to_string),
            attachment_ids: Vec::new(),
        };
        let send_text = serde_json::to_string(&send_cmd)
            .map_err(|e| RuntimeError::Other(format!("serialize ws send_message: {e}")))?;
        ws_write
            .send(Message::Text(send_text))
            .await
            .map_err(|e| RuntimeError::Other(format!("cloud ws send_message failed: {e}")))?;

        let initial_receipt = ProxyTurnReceipt {
            operation_id: op_id.clone(),
            remote_session_id: params.remote_session_id.to_string(),
            local_session_id: params.local_session_id.to_string(),
            status: "accepted".into(),
            final_text: None,
            error: None,
        };
        self.save_proxy_receipt(&params.principal.tenant_id, &initial_receipt)
            .await;

        let bridge_id = self.next_bridge_id.fetch_add(1, Ordering::Relaxed);
        let cancel_token = CancellationToken::new();
        if let Ok(mut guard) = self.active_ws_bridges.write() {
            if let Some(prev) = guard.insert(
                op_id.clone(),
                ActiveWsBridge {
                    id: bridge_id,
                    cancel: cancel_token.clone(),
                },
            ) {
                prev.cancel.cancel();
            }
        }

        let (mut outcome_tx, outcome_rx) = if params.local_operation_id.is_none() {
            let (tx, rx) = tokio::sync::oneshot::channel::<SyncTurnOutcome>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let host = self.host.clone();
        let principal = params.principal.clone();
        let local_sid = params.local_session_id.to_string();
        let remote_sid = params.remote_session_id.to_string();
        let bridge_op = op_id.clone();
        let local_op_owned = params.local_operation_id.map(str::to_string);
        let bridges_map = Arc::clone(&self.active_ws_bridges);
        let bridge_key = bridge_op.clone();
        let cancel_for_task = cancel_token.clone();

        tokio::spawn(async move {
            let _cleanup = BridgeCleanupGuard {
                bridges: bridges_map,
                key: bridge_key,
                id: bridge_id,
            };
            let mut observed_turn: u32 = 1;
            let mut step_ends: u32 = 0;
            let mut max_step: u32 = 0;
            let mut observed_reason: Option<String> = None;
            let mut accumulated_text = String::new();
            let mut terminal_status: Option<(String, Option<String>)> = None;

            loop {
                let next_msg = tokio::select! {
                    biased;
                    _ = cancel_for_task.cancelled() => {
                        if terminal_status.is_none() {
                            terminal_status = Some(("cancelled".to_string(), Some("cloud ws turn cancelled".into())));
                        }
                        break;
                    }
                    incoming = async {
                        if terminal_status.is_some() {
                            // Drain any trailing Projection/Error frame immediately following TurnEnd.
                            match tokio::time::timeout(Duration::from_millis(150), ws_read.next()).await {
                                Ok(Some(res)) => Some(res),
                                _ => None,
                            }
                        } else {
                            ws_read.next().await
                        }
                    } => incoming,
                };

                let Some(Ok(msg)) = next_msg else {
                    break;
                };
                match msg {
                    Message::Ping(p) => {
                        if ws_write.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => break,
                    Message::Text(text) => {
                        let Ok(wire_frame) = serde_json::from_str::<ServerWireFrame>(&text) else {
                            continue;
                        };
                        if !frame_matches_session(&wire_frame, &remote_sid) {
                            continue;
                        }

                        match &wire_frame {
                            ServerWireFrame::StreamFrame { frame, .. } => match frame {
                                StreamFrameDto::Start { turn, step }
                                | StreamFrameDto::End { turn, step, .. }
                                | StreamFrameDto::ThinkingDelta { turn, step, .. }
                                | StreamFrameDto::ToolCallDelta { turn, step, .. } => {
                                    observed_turn = *turn;
                                    max_step = max_step.max(*step);
                                }
                                StreamFrameDto::TextDelta { turn, step, text } => {
                                    observed_turn = *turn;
                                    max_step = max_step.max(*step);
                                    accumulated_text.push_str(text);
                                }
                            },
                            ServerWireFrame::SessionEvent { event, .. } => match &event.payload {
                                SessionEventPayloadDto::TurnStart { turn } => {
                                    observed_turn = *turn;
                                }
                                SessionEventPayloadDto::StepStart { turn, step } => {
                                    observed_turn = *turn;
                                    max_step = max_step.max(*step);
                                }
                                SessionEventPayloadDto::StepEnd { turn, step } => {
                                    observed_turn = *turn;
                                    step_ends = step_ends.saturating_add(1);
                                    max_step = max_step.max(*step);
                                }
                                SessionEventPayloadDto::AssistantMessage {
                                    turn,
                                    step,
                                    content,
                                    ..
                                } => {
                                    observed_turn = *turn;
                                    max_step = max_step.max(*step);
                                    let joined: String = content
                                        .iter()
                                        .filter_map(|b| match b {
                                            ContentBlockDto::Text { text } => Some(text.as_str()),
                                            _ => None,
                                        })
                                        .collect();
                                    if !joined.is_empty() {
                                        accumulated_text = joined;
                                    }
                                }
                                SessionEventPayloadDto::TurnEnd { turn, reason } => {
                                    observed_turn = *turn;
                                    observed_reason = Some(reason.clone());
                                    let status = match reason.as_str() {
                                        "completed" => "completed",
                                        "aborted" => "cancelled",
                                        "awaiting_human"
                                        | "supervisor_unavailable"
                                        | "loop_paused" => "awaiting_user",
                                        _ => "failed",
                                    };
                                    terminal_status = Some((status.to_string(), None));
                                }
                                _ => {}
                            },
                            ServerWireFrame::Error {
                                operation_id: err_op,
                                message,
                                ..
                            } => {
                                if err_op.as_deref().is_some_and(|id| id != bridge_op) {
                                    continue;
                                }
                                terminal_status =
                                    Some(("failed".to_string(), Some(message.clone())));
                            }
                            ServerWireFrame::Projection { snapshot, .. } => {
                                if snapshot.current_turn > 0 {
                                    observed_turn = snapshot.current_turn;
                                }
                            }
                        }

                        let (topic, rewritten) = rewrite_wire_frame(
                            wire_frame,
                            &local_sid,
                            &bridge_op,
                            local_op_owned.as_deref(),
                        );
                        if let Ok(payload) = serde_json::to_value(&rewritten) {
                            let _ = host.events_publish(&principal, topic, payload).await;
                        }
                    }
                    Message::Binary(_) | Message::Frame(_) => {}
                }
            }

            let _ = ws_write.send(Message::Close(None)).await;

            let (status, error) = terminal_status
                .unwrap_or_else(|| ("failed".to_string(), Some("cloud ws stream closed".into())));
            let final_receipt = ProxyTurnReceipt {
                operation_id: bridge_op.clone(),
                remote_session_id: remote_sid,
                local_session_id: local_sid,
                status,
                final_text: (!accumulated_text.is_empty()).then_some(accumulated_text),
                error,
            };
            if let Ok(val) = serde_json::to_value(&final_receipt) {
                let _ = host
                    .storage_set(&principal.tenant_id, &proxy_receipt_key(&bridge_op), val)
                    .await;
            }
            if let Some(tx) = outcome_tx.take() {
                let _ = tx.send(SyncTurnOutcome {
                    turn: observed_turn,
                    steps_executed: step_ends.max(max_step),
                    reason: observed_reason.unwrap_or_else(|| final_receipt.status.clone()),
                    final_text: final_receipt.final_text.clone().unwrap_or_default(),
                    error: final_receipt.error.clone(),
                });
            }
        });

        if let Some(rx) = outcome_rx {
            let mut drop_cancel = CancelOnDrop {
                token: cancel_token,
                armed: true,
            };
            let outcome = rx.await.map_err(|_| {
                RuntimeError::Other("cloud ws turn aborted before completion".into())
            })?;
            drop_cancel.armed = false;
            if let Some(err) = outcome.error {
                return Err(RuntimeError::Other(err));
            }
            return Ok(json!({
                "session_id": params.local_session_id,
                "remote_session_id": params.remote_session_id,
                "execution_target": "cloud",
                "turn": outcome.turn,
                "steps_executed": outcome.steps_executed,
                "reason": outcome.reason,
                "final_text": outcome.final_text,
            }));
        }

        Ok(json!({
            "session_id": params.local_session_id,
            "operation_id": params.local_operation_id,
            "remote_session_id": params.remote_session_id,
            "execution_target": "cloud",
            "reason": "accepted",
            "task": { "task_id": op_id },
        }))
    }

    /// Emit strictly canonical `ServerWireFrame` payloads for legacy HTTP-only Cloud turns.
    pub(crate) async fn emit_legacy_cloud_wire_frames(
        &self,
        principal: &PrincipalContext,
        local_session_id: &str,
        turn: u32,
        reason_str: String,
        final_text: String,
    ) {
        use agistack_contracts::{SessionEventDto, SessionSnapshotDto, TokenUsageDto};

        let stream_frame = ServerWireFrame::StreamFrame {
            session_id: local_session_id.to_string(),
            frame: StreamFrameDto::TextDelta {
                turn,
                step: 1,
                text: final_text,
            },
        };
        if let Ok(payload) = serde_json::to_value(&stream_frame) {
            let _ = self
                .host
                .events_publish(principal, TOPIC_WIRE_STREAM_FRAME, payload)
                .await;
        }
        let session_event = ServerWireFrame::SessionEvent {
            session_id: local_session_id.to_string(),
            event: SessionEventDto {
                ignorable: false,
                seq: 0,
                timestamp_ms: crate::device_registry::now_ms(),
                event_type: "turn_end".into(),
                text: None,
                payload: SessionEventPayloadDto::TurnEnd {
                    turn,
                    reason: reason_str.clone(),
                },
            },
        };
        if let Ok(payload) = serde_json::to_value(&session_event) {
            let _ = self
                .host
                .events_publish(principal, TOPIC_WIRE_SESSION_EVENT, payload)
                .await;
        }
        let projection = ServerWireFrame::Projection {
            session_id: local_session_id.to_string(),
            snapshot: SessionSnapshotDto {
                plugin_projections: Default::default(),
                session_id: local_session_id.to_string(),
                event_count: 1,
                active_surface_count: 0,
                current_turn: turn,
                total_usage: TokenUsageDto::default(),
                tool_cards: Vec::new(),
                team_tasks: Vec::new(),
                pending_inbox_next_turn: 0,
                pending_inbox_next_step: 0,
                pending_hitl_calls: Vec::new(),
                last_turn_end_reason: Some(reason_str),
            },
        };
        if let Ok(payload) = serde_json::to_value(&projection) {
            let _ = self
                .host
                .events_publish(principal, TOPIC_WIRE_PROJECTION, payload)
                .await;
        }
    }
}
