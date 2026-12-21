//! Device side of the read-only reconciliation protocol. A durable local
//! intent precedes acceptance. Neither a duplicate nor a query starts work.
use agistack_cloud_edge_contracts::DeviceTunnelFrame;
use tokio::sync::mpsc;

use super::*;

const UNCONFIRMED: &str = "AGENT_COMPLETION_UNCONFIRMED";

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

fn session_id(key: &str) -> String {
    format!(
        "cloud-task-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes())
    )
}

fn result_frame(id: &str, sid: &str, v: &serde_json::Value) -> Option<DeviceTunnelFrame> {
    if v["session_id"] != sid || v["operation_id"] != format!("device-{sid}") {
        return None;
    }
    let task_id = id.to_owned();
    match v["status"].as_str()? {
        "running" | "accepted" => Some(DeviceTunnelFrame::TaskAck {
            task_id,
            remote_session_id: sid.into(),
        }),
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

fn pending(frame: &DeviceTunnelFrame) -> bool {
    match frame {
        DeviceTunnelFrame::TaskAck { .. } | DeviceTunnelFrame::TaskPaused { .. } => true,
        DeviceTunnelFrame::TaskFailed { error, .. } => error == UNCONFIRMED,
        _ => false,
    }
}

impl CloudEdgeClient {
    // Query only the original operation. The Agent verifies the session
    // incarnation and any linked successor before returning its status.
    async fn device_operation(&self, sid: &str) -> Option<Value> {
        let op = format!("device-{sid}");
        let request = json!({
            "session_id": sid,
            "operation_id": op,
            "query_only": true,
            "bypass_execution_router": true,
        });
        let response = self
            .host
            .events_request(
                &PrincipalContext::local_desktop(),
                TOPIC_AGENT_CMD_SEND,
                request,
            )
            .await
            .ok()?;
        (response["session_id"] == sid && response["operation_id"] == op).then_some(response)
    }

    async fn device_receipt(
        &self,
        key: &str,
        id: &str,
        sid: &str,
    ) -> RuntimeResult<Option<DeviceTunnelFrame>> {
        let Some(value) = self.host.storage_get("default", key).await? else {
            return Ok(None);
        };
        let frame: DeviceTunnelFrame = serde_json::from_value(value)
            .map_err(|_| RuntimeError::Other("invalid device receipt".into()))?;
        match &frame {
            DeviceTunnelFrame::TaskPaused {
                task_id,
                remote_session_id,
                ..
            }
            | DeviceTunnelFrame::TaskAck {
                task_id,
                remote_session_id,
            } if task_id == id && remote_session_id == sid => Ok(Some(frame)),
            DeviceTunnelFrame::TaskCompleted { task_id, .. }
            | DeviceTunnelFrame::TaskFailed { task_id, .. }
                if task_id == id =>
            {
                Ok(Some(frame))
            }
            _ => Err(RuntimeError::Other("device receipt mismatch".into())),
        }
    }

    pub(crate) async fn saved_receipt(
        &self,
        key: &str,
        id: &str,
    ) -> RuntimeResult<Option<DeviceTunnelFrame>> {
        let sid = session_id(key);
        let Some(frame) = self.device_receipt(key, id, &sid).await? else {
            return Ok(None);
        };
        let ack = matches!(&frame, DeviceTunnelFrame::TaskAck { .. });
        if ack
            && self
                .dispatched_task_sessions
                .read()
                .is_ok_and(|running| running.get(key) == Some(&sid))
        {
            return Ok(Some(frame));
        }
        if self.allow_remote_dispatch() && pending(&frame) {
            if let Some(next) = self
                .device_operation(&sid)
                .await
                .and_then(|v| result_frame(id, &sid, &v))
            {
                if !matches!(next, DeviceTunnelFrame::TaskAck { .. }) {
                    self.host.storage_set("default", key, json!(next)).await?;
                }
                return Ok(Some(next));
            }
        }
        if ack {
            // No live operation could be verified. Never infer failure or
            // start another turn from a previous process's acknowledgement.
            return Ok(Some(DeviceTunnelFrame::TaskFailed {
                task_id: id.into(),
                error: UNCONFIRMED.into(),
            }));
        }
        Ok(Some(frame))
    }

    pub(crate) async fn cancel_device_task(
        &self,
        scope: &str,
        id: &str,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
    ) {
        let key = key(scope, id);
        let sid = session_id(&key);
        let Ok(Some(frame)) = self.device_receipt(&key, id, &sid).await else {
            return;
        };
        if !pending(&frame) {
            let _ = out_tx.try_send(frame);
            return;
        }

        // The acknowledgement can race the Agent reservation. Wait briefly
        // for the *same* operation to start. A stale session id alone never
        // authorizes a cancel. A cancel response is not a terminal receipt.
        for attempt in 0..=10 {
            if !self.allow_remote_dispatch() {
                return;
            }
            let state = self.device_operation(&sid).await;
            match state.as_ref().and_then(|v| v["status"].as_str()) {
                Some("running") => {
                    if !self.allow_remote_dispatch() {
                        return;
                    }
                    let _ = self
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_CANCEL,
                            json!({"session_id":sid,"bypass_execution_router":true}),
                        )
                        .await;
                    break;
                }
                None | Some("accepted" | "not_found")
                    if attempt < 10
                        && self
                            .dispatched_task_sessions
                            .read()
                            .is_ok_and(|running| running.get(&key) == Some(&sid)) =>
                {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
                _ => break,
            }
        }
        if let Ok(Some(result)) = self.saved_receipt(&key, id).await {
            let _ = out_tx.try_send(result);
        }
    }

    async fn reject_disabled(
        &self,
        key: &str,
        task_id: String,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
    ) {
        let frame = DeviceTunnelFrame::TaskFailed {
            task_id,
            error: "remote task dispatch is disabled by local device policy".into(),
        };
        if self
            .host
            .storage_set("default", key, json!(frame))
            .await
            .is_ok()
        {
            let _ = out_tx.try_send(frame);
        }
    }

    #[cfg(test)]
    pub(super) async fn start_device_task(
        self: &Arc<Self>,
        scope: &str,
        task_id: String,
        prompt: String,
        preset_id: Option<String>,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
    ) {
        self.start_device_task_with_spec(
            scope,
            DeviceTaskSpec {
                task_id,
                prompt,
                preset_id,
                workspace_hint: None,
                timeout_ms: None,
            },
            out_tx,
        )
        .await;
    }

    pub(crate) async fn start_device_task_with_spec(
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
            self.reject_disabled(&key, task_id, out_tx).await;
            return;
        }
        let remote_session_id = session_id(&key);
        let ack = DeviceTunnelFrame::TaskAck {
            task_id: task_id.clone(),
            remote_session_id: remote_session_id.clone(),
        };
        if self
            .host
            .storage_set("default", &key, json!(ack))
            .await
            .is_err()
        {
            return;
        }
        if !self.allow_remote_dispatch() {
            self.reject_disabled(&key, task_id, out_tx).await;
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
            let mut request = json!({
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
                request["workspace_root"] = json!(ws);
            }
            let exec_principal = PrincipalContext::local_desktop();
            let send_fut =
                client
                    .host
                    .events_request(&exec_principal, TOPIC_AGENT_CMD_SEND, request);
            let result = match timeout_ms.filter(|&ms| ms > 0) {
                Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), send_fut).await {
                    Ok(res) => res,
                    Err(_) => {
                        let _ = client
                            .host
                            .events_request(
                                &exec_principal,
                                TOPIC_AGENT_CMD_CANCEL,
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
                            error: UNCONFIRMED.into(),
                        },
                    )
                }
                Ok(v)
                    if v["session_id"] == remote_session_id
                        && v["turn"].is_u64()
                        && v["reason"] == "completed"
                        && v["final_text"].is_string() =>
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
                    error: UNCONFIRMED.into(),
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
