//! Cloud turn/control proxy and remote device listing for `CloudEdgeClient`.

use agistack_cloud_edge_contracts::{
    DispatchTaskRequest, DispatchedTaskDto, DispatchedTaskStatus, ExecutionTarget,
};
use agistack_harness::event_contracts::{
    TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{CloudBinding, CloudEdgeClient};

fn unconfirmed() -> RuntimeError {
    RuntimeError::Other("device dispatch unconfirmed".into())
}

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
            .filter(|b| b.owner.0 == principal.tenant_id && b.owner.1 == principal.user_id)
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
                let tenant = binding.tenant_id.as_deref().ok_or_else(unconfirmed)?;
                let req = DispatchTaskRequest {
                    device_id: device_id.clone(),
                    prompt: message.into(),
                    source_session_id: Some(local_session_id.into()),
                    preset_id: preset_id.map(str::to_owned),
                    ..Default::default()
                };
                let (key, id) =
                    crate::task_dispatcher::dispatch_identity(tenant, &binding.user_id, &req);
                let url = format!(
                    "{}/api/v1/p/{}/tasks",
                    binding.cloud_url,
                    crate::CLOUD_EDGE_PLUGIN_ID
                );
                let sent = self
                    .http
                    .post(&url)
                    .bearer_auth(&binding.token)
                    .json(&req)
                    .send()
                    .await;
                let response = match sent {
                    Ok(resp) if resp.status().is_success() => {
                        resp.json::<DispatchedTaskDto>().await.ok()
                    }
                    Ok(resp) if resp.status().is_client_error() => {
                        return Err(RuntimeError::Other(format!(
                            "cloud device dispatch rejected ({})",
                            resp.status()
                        )))
                    }
                    _ => None,
                };
                // A lost POST reply must never trigger another POST. Resolve
                // the deterministic receipt through an authenticated GET.
                let task = if let Some(task) = response {
                    task
                } else {
                    self.http
                        .get(format!("{url}/{id}"))
                        .bearer_auth(&binding.token)
                        .send()
                        .await
                        .and_then(reqwest::Response::error_for_status)
                        .map_err(|_| unconfirmed())?
                        .json::<DispatchedTaskDto>()
                        .await
                        .map_err(|_| unconfirmed())?
                };
                if task.task_id != id
                    || task.idempotency_key != key
                    || task.tenant_id != tenant
                    || task.user_id != binding.user_id
                    || task.prompt != message
                    || task.target_device_id != *device_id
                    || task.source_session_id.as_deref() != Some(local_session_id)
                {
                    return Err(unconfirmed());
                }
                let reason = match task.status {
                    _ if task.error.as_deref() == Some("AGENT_COMPLETION_UNCONFIRMED") => "unknown",
                    DispatchedTaskStatus::Completed
                        if task.final_text.is_some() && task.error.is_none() =>
                    {
                        "completed"
                    }
                    DispatchedTaskStatus::Failed => "error",
                    DispatchedTaskStatus::Cancelled => "aborted",
                    DispatchedTaskStatus::Running | DispatchedTaskStatus::WaitingApproval
                        if task
                            .remote_session_id
                            .as_ref()
                            .is_some_and(|s| !s.is_empty()) =>
                    {
                        "accepted"
                    }
                    _ => "unknown",
                };
                Ok(json!({
                    "session_id": local_session_id,
                    "steps_executed": 0,
                    "reason": reason,
                    "final_text": if reason=="completed" {task.final_text.as_deref()} else {None},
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
                if answer["session_id"] != remote_session_id
                    || answer["reason"].as_str().is_none_or(str::is_empty)
                    || (answer["reason"] == "completed" && !answer["turn"].is_u64())
                {
                    return Err(RuntimeError::Other("cloud turn unconfirmed".into()));
                }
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
        principal: &PrincipalContext,
        local_session_id: &str,
        target: &ExecutionTarget,
        action: &str,
        message: Option<&str>,
    ) -> RuntimeResult<Value> {
        let binding = self
            .binding
            .read()
            .ok()
            .and_then(|g| g.clone())
            .filter(|b| b.owner.0 == principal.tenant_id && b.owner.1 == principal.user_id)
            .ok_or_else(|| RuntimeError::Other("client is not connected to Cloud Host".into()))?;
        if let ExecutionTarget::Device { device_id } = target {
            if action != "cancel" {
                return Err(RuntimeError::Other("unsupported device control".into()));
            }
            return self
                .cancel_remote_device(&binding, local_session_id, device_id)
                .await;
        }
        let remote_session_id = self
            .paired_cloud_sessions
            .read()
            .ok()
            .and_then(|g| {
                g.get(&(principal.tenant_id.clone(), local_session_id.into()))
                    .cloned()
            })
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
        resp.error_for_status()
            .map_err(|_| unconfirmed())?
            .json()
            .await
            .map_err(|_| unconfirmed())
    }

    /// Resolve control against the original device receipt. In particular,
    /// never send a stop to a previous Cloud target of the same chat.
    async fn cancel_remote_device(
        &self,
        binding: &CloudBinding,
        sid: &str,
        device: &str,
    ) -> RuntimeResult<Value> {
        #[derive(serde::Deserialize)]
        struct List {
            tasks: Vec<DispatchedTaskDto>,
        }
        let url = format!(
            "{}/api/v1/p/{}/tasks",
            binding.cloud_url,
            crate::CLOUD_EDGE_PLUGIN_ID
        );
        let list: List = self
            .http
            .get(&url)
            .bearer_auth(&binding.token)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| unconfirmed())?
            .json()
            .await
            .map_err(|_| unconfirmed())?;
        let belongs = |t: &DispatchedTaskDto| {
            Some(t.tenant_id.as_str()) == binding.tenant_id.as_deref()
                && t.user_id == binding.user_id
                && t.target_device_id == device
                && t.source_session_id.as_deref() == Some(sid)
        };
        let mut pending = list
            .tasks
            .into_iter()
            .filter(|t| belongs(t) && !crate::task_dispatcher::terminal(&t.status));
        let task = pending.next().ok_or_else(unconfirmed)?;
        if pending.next().is_some() || !crate::task_dispatcher::valid_task_id(&task.task_id) {
            return Err(unconfirmed());
        }
        let reply: DispatchedTaskDto = self
            .http
            .post(format!("{url}/{}/cancel", task.task_id))
            .bearer_auth(&binding.token)
            .json(&json!({}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| unconfirmed())?
            .json()
            .await
            .map_err(|_| unconfirmed())?;
        if !belongs(&reply)
            || reply.task_id != task.task_id
            || reply.idempotency_key != task.idempotency_key
        {
            return Err(unconfirmed());
        }
        Ok(
            json!({"cancelled":reply.status==DispatchedTaskStatus::Cancelled,"stop_requested":!crate::task_dispatcher::terminal(&reply.status),"task":reply}),
        )
    }

    pub async fn list_cloud_devices(&self, principal: &PrincipalContext) -> RuntimeResult<Value> {
        let binding = self
            .binding
            .read()
            .ok()
            .and_then(|g| g.clone())
            .filter(|b| b.owner.0 == principal.tenant_id && b.owner.1 == principal.user_id)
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
