//! Cloud turn/control proxy and remote device listing for `CloudEdgeClient`.

use agistack_cloud_edge_contracts::ExecutionTarget;
use agistack_harness::event_contracts::{
    TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult};
use serde_json::{json, Value};
use uuid::Uuid;

use super::CloudEdgeClient;

impl CloudEdgeClient {
    /// Proxy a local session's turn to the bound Cloud Host (or remote device via Cloud)
    /// and relay its canonical wire frames onto the local HostEventBus (Goal 1).
    pub async fn proxy_turn_to_cloud(
        &self,
        principal: &PrincipalContext,
        local_session_id: &str,
        target: &ExecutionTarget,
        message: &str,
        preset_id: Option<&str>,
    ) -> RuntimeResult<Value> {
        let binding = self
            .binding
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| {
                RuntimeError::Other(
                    "client is not connected to a Cloud Host; connect in Cloud-Edge settings first"
                        .into(),
                )
            })?;

        match target {
            ExecutionTarget::Local => Err(RuntimeError::Other(
                "local target should not be proxied to cloud".into(),
            )),
            ExecutionTarget::Device { device_id } => {
                let resp = self
                    .http
                    .post(format!(
                        "{}/api/v1/p/{}/tasks",
                        binding.cloud_url,
                        crate::CLOUD_EDGE_PLUGIN_ID
                    ))
                    .bearer_auth(&binding.token)
                    .json(&json!({
                        "device_id": device_id,
                        "prompt": message,
                        "source_session_id": local_session_id,
                        "preset_id": preset_id,
                    }))
                    .send()
                    .await
                    .map_err(|e| {
                        RuntimeError::Other(format!("cloud device dispatch failed: {e}"))
                    })?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(RuntimeError::Other(format!(
                        "cloud device dispatch rejected ({status}): {body}"
                    )));
                }
                let task: Value = resp
                    .json()
                    .await
                    .map_err(|_| RuntimeError::Other("device dispatch unconfirmed".into()))?;
                if task["task_id"].as_str().is_none_or(str::is_empty)
                    || task["target_device_id"] != *device_id
                    || task["source_session_id"] != local_session_id
                {
                    return Err(RuntimeError::Other("device dispatch unconfirmed".into()));
                }
                let reason = match task["status"].as_str() {
                    Some("completed") => "completed",
                    Some("failed") => "error",
                    Some("cancelled") => "aborted",
                    Some("dispatched" | "running" | "waiting_approval") => "accepted",
                    _ => "unknown",
                };
                Ok(json!({
                    "session_id": local_session_id,
                    "steps_executed": 0,
                    "reason": reason,
                    "final_text": if reason=="completed" {task["final_text"].as_str()} else {None},
                    "delegated_target": target,
                    "task": task,
                }))
            }
            ExecutionTarget::Cloud => {
                let pair = (principal.tenant_id.clone(), local_session_id.to_owned());
                let remote_session_id = {
                    let existing = self
                        .paired_cloud_sessions
                        .read()
                        .ok()
                        .and_then(|g| g.get(&pair).cloned());
                    if let Some(id) = existing {
                        id
                    } else {
                        let new_id =
                            format!("cloud-{}", &Uuid::new_v4().simple().to_string()[..12]);
                        if let Ok(mut g) = self.paired_cloud_sessions.write() {
                            g.insert(pair, new_id.clone());
                        }
                        new_id
                    }
                };

                let resp = self
                    .http
                    .post(format!(
                        "{}/api/v1/p/agistack.agent-runtime/sessions/{}/messages",
                        binding.cloud_url, remote_session_id
                    ))
                    .bearer_auth(&binding.token)
                    .json(&json!({
                        "message": message,
                        "preset_id": preset_id,
                    }))
                    .send()
                    .await
                    .map_err(|e| RuntimeError::Other(format!("cloud turn proxy failed: {e}")))?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(RuntimeError::Other(format!(
                        "cloud host rejected turn ({status}): {body}"
                    )));
                }
                let mut answer: Value = resp.json().await.map_err(|e| {
                    RuntimeError::Other(format!("invalid cloud turn response: {e}"))
                })?;
                let final_text = answer
                    .get("final_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                // Relay canonical wire frames onto local HostEventBus so the local SPA renders immediately.
                let _ = self
                    .host
                    .events_publish(
                        principal,
                        TOPIC_WIRE_STREAM_FRAME,
                        json!({
                            "type": "stream_frame",
                            "session_id": local_session_id,
                            "frame": { "kind": "text_delta", "text": final_text },
                        }),
                    )
                    .await;
                let _ = self
                    .host
                    .events_publish(
                        principal,
                        TOPIC_WIRE_SESSION_EVENT,
                        json!({
                            "type": "session_event",
                            "session_id": local_session_id,
                            "remote_session_id": remote_session_id,
                            "execution_target": "cloud",
                        }),
                    )
                    .await;
                let _ = self
                    .host
                    .events_publish(
                        principal,
                        TOPIC_WIRE_PROJECTION,
                        json!({
                            "type": "projection",
                            "session_id": local_session_id,
                            "execution_target": "cloud",
                        }),
                    )
                    .await;

                if let Some(obj) = answer.as_object_mut() {
                    obj.insert(
                        "session_id".into(),
                        Value::String(local_session_id.to_string()),
                    );
                    obj.insert("remote_session_id".into(), Value::String(remote_session_id));
                    obj.insert("execution_target".into(), Value::String("cloud".into()));
                }
                Ok(answer)
            }
        }
    }

    pub async fn proxy_control_to_cloud(
        &self,
        tenant_id: &str,
        local_session_id: &str,
        action: &str,
        message: Option<&str>,
    ) -> RuntimeResult<Value> {
        let binding = self
            .binding
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("client is not connected to Cloud Host".into()))?;
        let remote_session_id = self
            .paired_cloud_sessions
            .read()
            .ok()
            .and_then(|g| g.get(&(tenant_id.into(), local_session_id.into())).cloned())
            .ok_or_else(|| RuntimeError::Other("remote session unconfirmed".into()))?;

        let (path, body) = match action {
            "steer" => (
                format!(
                    "{}/api/v1/p/agistack.agent-runtime/sessions/{}/steer",
                    binding.cloud_url, remote_session_id
                ),
                json!({ "message": message.unwrap_or("") }),
            ),
            "cancel" => (
                format!(
                    "{}/api/v1/p/agistack.agent-runtime/sessions/{}/cancel",
                    binding.cloud_url, remote_session_id
                ),
                json!({}),
            ),
            other => {
                return Err(RuntimeError::Other(format!(
                    "unsupported remote control action '{other}'"
                )));
            }
        };
        let resp = self
            .http
            .post(path)
            .bearer_auth(&binding.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| RuntimeError::Other(format!("cloud control proxy failed: {e}")))?;
        let val: Value = resp.json().await.unwrap_or(json!({ "ok": true }));
        Ok(val)
    }

    pub async fn list_cloud_devices(&self) -> RuntimeResult<Value> {
        let binding = self
            .binding
            .read()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| RuntimeError::Other("not connected to cloud".into()))?;
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/p/{}/devices",
                binding.cloud_url,
                crate::CLOUD_EDGE_PLUGIN_ID
            ))
            .bearer_auth(&binding.token)
            .send()
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        resp.json()
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }
}
