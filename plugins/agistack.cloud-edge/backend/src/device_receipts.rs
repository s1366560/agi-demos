//! Device side of the read-only reconciliation protocol. A durable local
//! intent precedes acceptance. Neither a duplicate nor a query starts work.
use agistack_cloud_edge_contracts::DeviceTunnelFrame;
use tokio::sync::mpsc;

use super::*;

pub(crate) struct DeviceTaskSpec {
    pub task_id: String,
    pub prompt: String,
    pub preset_id: Option<String>,
    pub workspace_hint: Option<String>,
    pub timeout_ms: Option<u64>,
}

pub(crate) fn key(scope: &str, id: &str) -> String {
    let identity = json!([scope, id]).to_string();
    format!(
        "device_receipts/{}",
        Uuid::new_v5(&Uuid::NAMESPACE_URL, identity.as_bytes())
    )
}

fn result_frame(id: &str, sid: &str, v: &serde_json::Value) -> Option<DeviceTunnelFrame> {
    if v["session_id"] != sid || v["operation_id"] != format!("device-{sid}") {
        return None;
    }
    let task_id = id.to_owned();
    match v["status"].as_str()? {
        "completed" => Some(DeviceTunnelFrame::TaskCompleted {
            task_id,
            final_text: v["final_text"].as_str()?.to_string(),
        }),
        "awaiting_user" => Some(DeviceTunnelFrame::TaskPaused {
            task_id,
            remote_session_id: sid.into(),
            code: v["failure"]["code"]
                .as_str()
                .filter(|c| matches!(*c, "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED"))
                .unwrap_or("AWAITING_HUMAN")
                .into(),
        }),
        "cancelled" => Some(DeviceTunnelFrame::TaskFailed {
            task_id,
            error: "AGENT_ABORTED".into(),
        }),
        "failed" | "rejected" => Some(DeviceTunnelFrame::TaskFailed {
            task_id,
            error: "AGENT_FAILED".into(),
        }),
        _ => None,
    }
}

impl CloudEdgeClient {
    pub(crate) async fn saved_receipt(
        &self,
        key: &str,
        id: &str,
    ) -> RuntimeResult<Option<DeviceTunnelFrame>> {
        let Some(value) = self.host.storage_get("default", key).await? else {
            return Ok(None);
        };
        let frame: DeviceTunnelFrame = serde_json::from_value(value)
            .map_err(|_| RuntimeError::Other("invalid device receipt".into()))?;
        // Never send a prompt while reconciling a lost ACK or a pause. The
        // operation name is derived from the original scoped key, not a peer.
        let sid = format!(
            "cloud-task-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
        );
        let pending = match &frame {
            DeviceTunnelFrame::TaskPaused {
                task_id,
                remote_session_id,
                ..
            } => task_id == id && remote_session_id == &sid,
            DeviceTunnelFrame::TaskAck {
                task_id,
                remote_session_id,
            } => {
                task_id == id
                    && remote_session_id == &sid
                    && !self
                        .dispatched_task_sessions
                        .read()
                        .is_ok_and(|running| running.contains_key(key))
            }
            DeviceTunnelFrame::TaskFailed { task_id, error } => {
                task_id == id && error == "AGENT_COMPLETION_UNCONFIRMED"
            }
            _ => false,
        };
        if pending && self.allow_remote_dispatch() {
            let exec_principal = self.inbound_execution_principal();
            if let Ok(v) = self
                .host
                .events_request(
                    &exec_principal,
                    TOPIC_AGENT_CMD_SEND,
                    json!({
                        "session_id": sid,
                        "operation_id": format!("device-{sid}"),
                        "query_only": true,
                        "bypass_execution_router": true,
                    }),
                )
                .await
            {
                if let Some(next) = result_frame(id, &sid, &v) {
                    self.host.storage_set("default", key, json!(next)).await?;
                    return Ok(Some(next));
                }
            }
        }
        match &frame {
            DeviceTunnelFrame::TaskPaused { .. } if pending => Ok(Some(frame)),
            DeviceTunnelFrame::TaskCompleted { task_id, .. }
            | DeviceTunnelFrame::TaskFailed { task_id, .. }
                if task_id == id =>
            {
                Ok(Some(frame))
            }
            DeviceTunnelFrame::TaskAck {
                task_id,
                remote_session_id,
            } if task_id == id => {
                if self
                    .dispatched_task_sessions
                    .read()
                    .is_ok_and(|running| running.get(key) == Some(remote_session_id))
                {
                    Ok(Some(frame))
                } else {
                    // The previous process accepted the task. An absent live
                    // session is not evidence of cancellation or failure.
                    Ok(Some(DeviceTunnelFrame::TaskFailed {
                        task_id: id.into(),
                        error: "AGENT_COMPLETION_UNCONFIRMED".into(),
                    }))
                }
            }
            _ => Err(RuntimeError::Other("device receipt mismatch".into())),
        }
    }

    pub(crate) async fn start_device_task(
        self: &Arc<Self>,
        scope: &str,
        spec: DeviceTaskSpec,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
    ) {
        let DeviceTaskSpec {
            task_id,
            prompt,
            preset_id,
            workspace_hint,
            timeout_ms,
        } = spec;
        let key = key(scope, &task_id);
        // One inbound loop per connection. Serialize the short reservation
        // section across tunnel replacement, never the agent turn.
        let guard = self.receipt_lock.lock().await;
        match self.saved_receipt(&key, &task_id).await {
            Ok(Some(frame)) => {
                let _ = out_tx.try_send(frame);
                return;
            }
            Err(_) => return,
            Ok(None) => {}
        }
        if !self.allow_remote_dispatch() {
            let _ = out_tx.try_send(DeviceTunnelFrame::TaskFailed {
                task_id,
                error: "remote task dispatch is disabled by local device policy".into(),
            });
            return;
        }
        let remote_session_id = format!(
            "cloud-task-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
        );
        let ack = DeviceTunnelFrame::TaskAck {
            task_id: task_id.clone(),
            remote_session_id: remote_session_id.clone(),
        };
        if self
            .host
            .storage_set("default", &key, json!(ack))
            .await
            .is_err()
            || !self.allow_remote_dispatch()
        {
            return;
        }
        let Ok(mut sessions) = self.dispatched_task_sessions.write() else {
            return;
        };
        sessions.insert(key.clone(), remote_session_id.clone());
        drop(sessions);
        if let Ok(mut relays) = self.active_task_wire_relays.write() {
            relays.insert(remote_session_id.clone(), (task_id.clone(), out_tx.clone()));
        }
        drop(guard);
        let _ = out_tx.try_send(ack);
        let client = Arc::clone(self);
        tokio::spawn(async move {
            let exec_principal = client.inbound_execution_principal();
            let mut req_payload = json!({
                "session_id": remote_session_id,
                "operation_id": format!("device-{remote_session_id}"),
                "query_only": false,
                "message": prompt,
                "preset_id": preset_id,
                "bypass_execution_router": true,
            });
            if let Some(ws) = workspace_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                req_payload["workspace_root"] = json!(ws);
            }
            let send_fut =
                client
                    .host
                    .events_request(&exec_principal, TOPIC_AGENT_CMD_SEND, req_payload);
            let result = match timeout_ms.filter(|&ms| ms > 0) {
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), send_fut).await {
                    Ok(res) => res,
                    Err(_) => {
                        let _ = client
                            .host
                            .events_request(
                                &exec_principal,
                                agistack_harness::event_contracts::TOPIC_AGENT_CMD_CANCEL,
                                json!({
                                    "session_id": remote_session_id,
                                    "bypass_execution_router": true,
                                }),
                            )
                            .await;
                        Err(RuntimeError::Other(format!(
                            "dispatched task timed out after {ms}ms"
                        )))
                    }
                },
                None => send_fut.await,
            };
            let frame = match result {
                Ok(v) if v["operation_id"].is_string() => {
                    result_frame(&task_id, &remote_session_id, &v).unwrap_or(
                        DeviceTunnelFrame::TaskFailed {
                            task_id,
                            error: "AGENT_COMPLETION_UNCONFIRMED".into(),
                        },
                    )
                }
                Ok(v)
                    if v["session_id"] == remote_session_id
                        && v["turn"].is_u64()
                        && v["reason"] == "completed" =>
                {
                    DeviceTunnelFrame::TaskCompleted {
                        task_id,
                        final_text: v["final_text"].as_str().unwrap_or("").into(),
                    }
                }
                Ok(v)
                    if v["session_id"] == remote_session_id
                        && v["turn"].is_u64()
                        && v["reason"] == "aborted" =>
                {
                    DeviceTunnelFrame::TaskFailed {
                        task_id,
                        error: "AGENT_ABORTED".into(),
                    }
                }
                Err(RuntimeError::Other(msg)) if msg.contains("timed out") => {
                    DeviceTunnelFrame::TaskFailed {
                        task_id,
                        error: msg,
                    }
                }
                _ => DeviceTunnelFrame::TaskFailed {
                    task_id,
                    error: "AGENT_COMPLETION_UNCONFIRMED".into(),
                },
            };
            // Save first so a broken socket or a lost frame can be reconciled.
            if client
                .host
                .storage_set("default", &key, json!(frame))
                .await
                .is_err()
            {
                tracing::warn!("could not persist local device result");
            }
            if let Ok(mut relays) = client.active_task_wire_relays.write() {
                relays.remove(&remote_session_id);
            }
            if let Ok(mut sessions) = client.dispatched_task_sessions.write() {
                sessions.remove(&key);
            }
            let _ = out_tx.send(frame).await;
        });
    }
}
