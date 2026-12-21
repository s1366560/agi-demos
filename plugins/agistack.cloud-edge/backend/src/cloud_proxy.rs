//! Route operations and controls to a bound Cloud or an owned device.
//!
//! All outbound HTTP traffic runs strictly through `agistack-net-guard` (`prepare_http`).
//! Desktop -> Cloud turns stream canonical `ServerWireFrame` frames over `/api/v1/ws`
//! (`cloud_ws_bridge`) and control actions (`steer`/`cancel`) derive deterministic
//! `remote_session_id` seamlessly even after Desktop restarts.

use std::time::Duration;

use agistack_cloud_edge_contracts::{
    DispatchTaskRequest, DispatchedTaskDto, DispatchedTaskStatus, ExecutionTarget,
};
use agistack_net_guard::read_response_json_strict;
use agistack_plugin_sdk::native::journal::ScopedJournal;
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::binding_store::{CloudBinding, MAX_CLOUD_JSON_BYTES};
use crate::cloud_ws_bridge::WsTurnDispatchParams;
use crate::task_dispatcher::{dispatch_identity, terminal, TaskDispatcher};

use super::{CloudEdgeClient, RemoteTurn};

const PROXY_HTTP_TIMEOUT: Duration = Duration::from_secs(60);

fn unconfirmed() -> RuntimeError {
    RuntimeError::Other("device dispatch unconfirmed".into())
}

// Stable across process restarts. Rebinding to another principal, device or
// project must not expose the previous remote session or its operation keys.
fn session_key(binding: &CloudBinding, sid: &str) -> (String, String) {
    (
        json!([binding.owner, binding.scope]).to_string(),
        sid.to_owned(),
    )
}

fn stable_id(key: Value) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, key.to_string().as_bytes())
}

pub(crate) fn deterministic_remote_session_id(
    binding: &CloudBinding,
    local_session_id: &str,
) -> String {
    let pair = session_key(binding, local_session_id);
    format!("cloud-{}", stable_id(json!(pair)))
}

fn pause_reason(code: Option<&str>) -> &'static str {
    match code {
        Some("SUPERVISOR_UNAVAILABLE") => "supervisor_unavailable",
        Some("LOOP_PAUSED") => "loop_paused",
        _ => "awaiting_human",
    }
}

fn pending_reply(local_session_id: &str, operation_id: Option<&str>, task_id: &str) -> Value {
    json!({
        "session_id": local_session_id,
        "operation_id": operation_id,
        "reason": "unknown",
        "task": { "task_id": task_id },
    })
}

fn device_answer(
    local_session_id: &str,
    operation_id: Option<&str>,
    target: &ExecutionTarget,
    task: DispatchedTaskDto,
) -> RuntimeResult<Value> {
    let reason = match task.status {
        _ if task.error.as_deref() == Some("AGENT_COMPLETION_UNCONFIRMED") => "unknown",
        DispatchedTaskStatus::Completed if task.final_text.is_some() && task.error.is_none() => {
            "completed"
        }
        DispatchedTaskStatus::WaitingIntervention => pause_reason(task.error.as_deref()),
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
        "operation_id": operation_id,
        "steps_executed": 0,
        "reason": reason,
        "final_text": if reason == "completed" { task.final_text.as_deref() } else { None },
        "delegated_target": target,
        "task": task,
    }))
}

pub(crate) struct ExecutionRoute<'a> {
    pub client: &'a CloudEdgeClient,
    pub tasks: &'a TaskDispatcher,
    pub journal: RuntimeResult<ScopedJournal>,
    pub principal: PrincipalContext,
    pub sid: &'a str,
    pub target: &'a ExecutionTarget,
}

impl ExecutionRoute<'_> {
    fn device(&self) -> Option<&str> {
        if let ExecutionTarget::Device { device_id } = self.target {
            if self.client.runtime_profile.eq_ignore_ascii_case("cloud") {
                return Some(device_id);
            }
        }
        None
    }

    // A web session already runs at the hub. Use its own authenticated
    // journal and tunnel instead of looking for another cloud binding.
    pub async fn turn(&self, turn: RemoteTurn<'_>) -> RuntimeResult<Value> {
        let Some(device) = self.device() else {
            return self
                .client
                .proxy_turn_to_cloud(&self.principal, self.sid, self.target, turn)
                .await;
        };
        let journal = self.journal.as_ref().map_err(|_| unconfirmed())?;
        let p = journal.bound_principal()?;
        let (operation_id, message, preset_id, expected) = match turn {
            RemoteTurn::Dispatch {
                message,
                preset_id,
                operation_id,
            } => (operation_id, message, preset_id, None),
            RemoteTurn::Query {
                operation_id,
                task_id,
                ..
            } => (Some(operation_id), "", None, Some(task_id)),
        };
        let request = DispatchTaskRequest {
            device_id: device.into(),
            prompt: message.into(),
            preset_id: preset_id.map(str::to_owned),
            source_session_id: Some(self.sid.into()),
            idempotency_key: operation_id.map(|op| {
                format!(
                    "edge-{}",
                    stable_id(json!([p.tenant_id, p.user_id, self.sid, self.target, op]))
                )
            }),
            ..Default::default()
        };
        let (key, id) = dispatch_identity(&p.tenant_id, &p.user_id, &request);
        let task = if let Some(expected) = expected {
            if id != expected {
                return Err(unconfirmed());
            }
            self.tasks
                .get_task(&p, journal, &id)
                .await?
                .ok_or_else(unconfirmed)?
        } else {
            let write = journal.with_permission("agistack.cloud-edge:dispatch")?;
            self.tasks.dispatch_task(&p, &write, request).await?
        };
        if task.task_id != id
            || task.idempotency_key != key
            || task.target_device_id != device
            || task.source_session_id.as_deref() != Some(self.sid)
        {
            return Err(unconfirmed());
        }
        device_answer(self.sid, operation_id, self.target, task)
    }

    pub async fn control(&self, action: &str, message: Option<&str>) -> RuntimeResult<Value> {
        let Some(device) = self.device() else {
            return self
                .client
                .proxy_control_to_cloud(&self.principal, self.sid, self.target, action, message)
                .await;
        };
        if action != "cancel" {
            return Err(RuntimeError::Other("unsupported device control".into()));
        }
        let journal = self
            .journal
            .as_ref()
            .map_err(|_| unconfirmed())?
            .with_permission("agistack.cloud-edge:dispatch")?;
        let p = journal.bound_principal()?;
        let mut pending = self
            .tasks
            .list_tasks(&p, &journal)
            .await?
            .into_iter()
            .filter(|t| {
                t.target_device_id == device
                    && t.source_session_id.as_deref() == Some(self.sid)
                    && !terminal(&t.status)
            });
        let task = pending.next().ok_or_else(unconfirmed)?;
        if pending.next().is_some() {
            return Err(unconfirmed());
        }
        let reply = self.tasks.cancel_task(&p, &journal, &task.task_id).await?;
        Ok(json!({
            "cancelled": reply.status == DispatchedTaskStatus::Cancelled,
            "stop_requested": !terminal(&reply.status),
            "task": reply,
        }))
    }
}

struct DeviceTurnParams<'a> {
    binding: &'a CloudBinding,
    local_session_id: &'a str,
    target: &'a ExecutionTarget,
    device_id: &'a str,
    message: &'a str,
    preset_id: Option<&'a str>,
    operation_id: Option<&'a str>,
    remote_op: Option<String>,
    query_task: Option<&'a str>,
}

struct CloudTurnParams<'a> {
    principal: &'a PrincipalContext,
    binding: &'a CloudBinding,
    pair: (String, String),
    local_session_id: &'a str,
    message: &'a str,
    preset_id: Option<&'a str>,
    operation_id: Option<&'a str>,
    remote_op: Option<String>,
    query_task: Option<&'a str>,
    include_final_text: bool,
}

impl CloudEdgeClient {
    async fn receipt_get<T: serde::de::DeserializeOwned>(
        &self,
        binding: &CloudBinding,
        url: String,
    ) -> Option<T> {
        let (client, validated_url) = self.prepare_http(&url, PROXY_HTTP_TIMEOUT).await.ok()?;
        let resp = client
            .get(validated_url)
            .bearer_auth(&binding.token)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        read_response_json_strict::<T>(resp, MAX_CLOUD_JSON_BYTES)
            .await
            .ok()
    }

    /// Proxy a local session's turn to the bound Cloud Host (or remote device via Cloud)
    /// without creating a second local history for that operation.
    pub async fn proxy_turn_to_cloud(
        &self,
        principal: &PrincipalContext,
        local_session_id: &str,
        target: &ExecutionTarget,
        turn: RemoteTurn<'_>,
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

        let (message, preset_id, operation_id, query_task, include_final_text) = match turn {
            RemoteTurn::Dispatch {
                message,
                preset_id,
                operation_id,
            } => (message, preset_id, operation_id, None, false),
            RemoteTurn::Query {
                operation_id,
                task_id,
                include_final_text,
            } => (
                "",
                None,
                Some(operation_id),
                Some(task_id),
                include_final_text,
            ),
        };
        if operation_id.is_some_and(|id| {
            !(1..=128).contains(&id.len())
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) {
            return Err(RuntimeError::Other("invalid operation id".into()));
        }
        let pair = session_key(&binding, local_session_id);
        let remote_op =
            operation_id.map(|id| format!("edge-{}", stable_id(json!([pair, target, id]))));
        match target {
            ExecutionTarget::Local => Err(RuntimeError::Other(
                "local target should not be proxied to cloud".into(),
            )),
            ExecutionTarget::Device { device_id } => {
                self.proxy_device_turn(DeviceTurnParams {
                    binding: &binding,
                    local_session_id,
                    target,
                    device_id,
                    message,
                    preset_id,
                    operation_id,
                    remote_op,
                    query_task,
                })
                .await
            }
            ExecutionTarget::Cloud => {
                self.proxy_cloud_session_turn(CloudTurnParams {
                    principal,
                    binding: &binding,
                    pair,
                    local_session_id,
                    message,
                    preset_id,
                    operation_id,
                    remote_op,
                    query_task,
                    include_final_text,
                })
                .await
            }
        }
    }

    async fn proxy_device_turn(&self, params: DeviceTurnParams<'_>) -> RuntimeResult<Value> {
        let DeviceTurnParams {
            binding,
            local_session_id,
            target,
            device_id,
            message,
            preset_id,
            operation_id,
            remote_op,
            query_task,
        } = params;
        let tenant = binding.tenant_id.as_deref().ok_or_else(unconfirmed)?;
        let req = DispatchTaskRequest {
            device_id: device_id.to_string(),
            prompt: message.into(),
            idempotency_key: remote_op,
            source_session_id: Some(local_session_id.into()),
            preset_id: preset_id.map(str::to_owned),
            ..Default::default()
        };
        let (key, id) = dispatch_identity(tenant, &binding.user_id, &req);
        let url = format!(
            "{}/api/v1/p/{}/tasks",
            binding.cloud_url,
            crate::CLOUD_EDGE_PLUGIN_ID
        );
        let response = if let Some(expected) = query_task {
            if id != expected {
                return Err(unconfirmed());
            }
            None
        } else {
            let (client, validated_url) = self.prepare_http(&url, PROXY_HTTP_TIMEOUT).await?;
            let sent = client
                .post(validated_url)
                .bearer_auth(&binding.token)
                .json(&req)
                .send()
                .await;
            match sent {
                Ok(resp) if resp.status().is_success() => {
                    read_response_json_strict::<DispatchedTaskDto>(resp, MAX_CLOUD_JSON_BYTES)
                        .await
                        .ok()
                }
                Ok(resp) if resp.status().is_client_error() => {
                    return Err(RuntimeError::Other(format!(
                        "cloud device dispatch rejected ({})",
                        resp.status()
                    )));
                }
                _ => None,
            }
        };
        // A lost POST reply must never trigger another POST. Resolve
        // the deterministic receipt through an authenticated GET.
        let task = if let Some(task) = response {
            task
        } else {
            let Some(task) = self
                .receipt_get::<DispatchedTaskDto>(binding, format!("{url}/{id}"))
                .await
            else {
                if operation_id.is_some() {
                    return Ok(pending_reply(local_session_id, operation_id, &id));
                }
                return Err(unconfirmed());
            };
            task
        };
        if task.task_id != id
            || task.idempotency_key != key
            || task.tenant_id != tenant
            || task.user_id != binding.user_id
            || (query_task.is_none() && task.prompt != message)
            || task.target_device_id != device_id
            || task.source_session_id.as_deref() != Some(local_session_id)
        {
            return Err(unconfirmed());
        }
        device_answer(local_session_id, operation_id, target, task)
    }

    async fn proxy_cloud_session_turn(&self, params: CloudTurnParams<'_>) -> RuntimeResult<Value> {
        let CloudTurnParams {
            principal,
            binding,
            pair,
            local_session_id,
            message,
            preset_id,
            operation_id,
            remote_op,
            query_task,
            include_final_text,
        } = params;
        let remote_session_id = format!("cloud-{}", stable_id(json!(pair)));
        let base = format!("{}/api/v1/p/agistack.agent-runtime", binding.cloud_url);

        // Preferred path (`F1.4a`): non-blocking real-time canonical ServerWireFrame WS bridge.
        if query_task.is_none() && self.cloud_ws_bridge_enabled {
            self.paired_cloud_sessions
                .write()
                .map_err(|_| unconfirmed())?
                .insert(pair.clone(), remote_session_id.clone());
            return self
                .dispatch_cloud_turn_over_ws(WsTurnDispatchParams {
                    principal,
                    binding,
                    local_session_id,
                    remote_session_id: &remote_session_id,
                    local_operation_id: operation_id,
                    remote_op: remote_op.as_deref(),
                    message,
                    preset_id,
                })
                .await;
        }

        // Query path: check local WS proxy receipt if already terminal before hitting Cloud HTTP.
        if let (Some(expected), Some(op)) = (query_task, remote_op.as_deref()) {
            if op != expected {
                return Err(unconfirmed());
            }
            if let Some(local_rec) = self.load_proxy_receipt(&principal.tenant_id, op).await {
                if local_rec.remote_session_id == remote_session_id
                    && matches!(
                        local_rec.status.as_str(),
                        "completed" | "cancelled" | "failed"
                    )
                    && (!include_final_text
                        || local_rec.status != "completed"
                        || local_rec.final_text.is_some())
                {
                    let reason = match local_rec.status.as_str() {
                        "completed" => "completed",
                        "cancelled" => "aborted",
                        _ => "error",
                    };
                    let mut reply = json!({
                        "session_id": local_session_id,
                        "operation_id": operation_id,
                        "remote_session_id": remote_session_id,
                        "execution_target": "cloud",
                        "reason": reason,
                        "task": { "task_id": op },
                    });
                    if include_final_text && reason == "completed" {
                        reply["final_text"] = json!(local_rec.final_text);
                    }
                    return Ok(reply);
                }
            }
        }

        let response = if let Some(expected) = query_task {
            if remote_op.as_deref() != Some(expected) {
                return Err(unconfirmed());
            }
            None
        } else {
            self.paired_cloud_sessions
                .write()
                .map_err(|_| unconfirmed())?
                .insert(pair, remote_session_id.clone());
            let mut request = json!({ "message": message, "preset_id": preset_id });
            if let Some(op) = &remote_op {
                request["operation_id"] = json!(op);
            }
            let post_url = format!("{base}/sessions/{remote_session_id}/messages");
            let (client, validated_url) = self.prepare_http(&post_url, PROXY_HTTP_TIMEOUT).await?;
            let sent = client
                .post(validated_url)
                .bearer_auth(&binding.token)
                .json(&request)
                .send()
                .await;
            match sent {
                Ok(resp) if resp.status().is_success() => {
                    read_response_json_strict::<Value>(resp, MAX_CLOUD_JSON_BYTES)
                        .await
                        .ok()
                }
                Ok(resp) if resp.status().is_client_error() => {
                    return Err(RuntimeError::Other(format!(
                        "cloud host rejected turn ({})",
                        resp.status()
                    )));
                }
                _ => None,
            }
        };

        if let Some(op) = remote_op {
            // A lost reply is reconciled by query only. Never retry the write.
            let output = if include_final_text {
                "&include_final_text=true"
            } else {
                ""
            };
            let query_url = |key: &str| {
                format!("{base}/operations/{key}?session_id={remote_session_id}{output}")
            };
            let mut receipt = match response {
                Some(receipt) => receipt,
                None => match self.receipt_get::<Value>(binding, query_url(&op)).await {
                    Some(value) => value,
                    None => return Ok(pending_reply(local_session_id, operation_id, &op)),
                },
            };
            if receipt["operation_id"] != op || receipt["session_id"] != remote_session_id {
                return Err(unconfirmed());
            }
            // Only follow validated receipt links under the same binding. No new POST.
            let mut seen = std::collections::BTreeSet::from([op.clone()]);
            while let Some(next) = receipt["successor_id"].as_str().map(str::to_owned) {
                if !next.strip_prefix("resume-").is_some_and(|hex| {
                    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
                }) || seen.len() >= 64
                    || !seen.insert(next.clone())
                {
                    return Err(unconfirmed());
                }
                let Some(linked) = self.receipt_get::<Value>(binding, query_url(&next)).await
                else {
                    return Ok(pending_reply(local_session_id, operation_id, &op));
                };
                receipt = linked;
                if receipt["operation_id"] != next || receipt["session_id"] != remote_session_id {
                    return Err(unconfirmed());
                }
            }
            let reason = match receipt["status"].as_str() {
                Some("awaiting_user") => pause_reason(receipt["failure"]["code"].as_str()),
                Some("completed") => "completed",
                Some("accepted" | "running" | "pending" | "cancelling") => "accepted",
                Some("cancelled") => "aborted",
                Some("failed" | "rejected") => "error",
                _ => "unknown",
            };
            let mut reply = json!({
                "session_id": local_session_id,
                "operation_id": operation_id,
                "remote_session_id": remote_session_id,
                "execution_target": "cloud",
                "reason": reason,
                "task": { "task_id": op },
            });
            if include_final_text && reason == "completed" {
                reply["final_text"] = receipt["final_text"].take();
            }
            return Ok(reply);
        }

        let mut answer = response.ok_or_else(unconfirmed)?;
        if answer["session_id"] != remote_session_id
            || answer["reason"].as_str().is_none_or(str::is_empty)
            || (answer["reason"] == "completed" && !answer["turn"].is_u64())
        {
            return Err(RuntimeError::Other("cloud turn unconfirmed".into()));
        }
        let turn = answer["turn"].as_u64().unwrap_or(1) as u32;
        let reason_str = answer["reason"].as_str().unwrap_or("completed").to_string();
        let final_text = answer
            .get("final_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        self.emit_legacy_cloud_wire_frames(
            principal,
            local_session_id,
            turn,
            reason_str,
            final_text,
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
        // Derive deterministic `remote_session_id` if in-memory cache was cleared by a Desktop restart.
        let remote_session_id = self
            .paired_cloud_sessions
            .read()
            .ok()
            .and_then(|g| g.get(&session_key(&binding, local_session_id)).cloned())
            .unwrap_or_else(|| deterministic_remote_session_id(&binding, local_session_id));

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
        let (client, validated_url) = self.prepare_http(&path, Duration::from_secs(30)).await?;
        let resp = client
            .post(validated_url)
            .bearer_auth(&binding.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| RuntimeError::Other(format!("cloud control proxy failed: {e}")))?;
        let resp = resp.error_for_status().map_err(|_| unconfirmed())?;
        read_response_json_strict(resp, MAX_CLOUD_JSON_BYTES)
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
        let (client, validated_url) = self
            .prepare_http(&url, PROXY_HTTP_TIMEOUT)
            .await
            .map_err(|_| unconfirmed())?;
        let list_resp = client
            .get(validated_url)
            .bearer_auth(&binding.token)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| unconfirmed())?;
        let list: List = read_response_json_strict(list_resp, MAX_CLOUD_JSON_BYTES)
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
            .filter(|t| belongs(t) && !terminal(&t.status));
        let task = pending.next().ok_or_else(unconfirmed)?;
        if pending.next().is_some() || !crate::task_dispatcher::valid_task_id(&task.task_id) {
            return Err(unconfirmed());
        }
        let cancel_url = format!("{url}/{}/cancel", task.task_id);
        let (cancel_client, validated_cancel) = self
            .prepare_http(&cancel_url, PROXY_HTTP_TIMEOUT)
            .await
            .map_err(|_| unconfirmed())?;
        let reply_resp = cancel_client
            .post(validated_cancel)
            .bearer_auth(&binding.token)
            .json(&json!({}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| unconfirmed())?;
        let reply: DispatchedTaskDto = read_response_json_strict(reply_resp, MAX_CLOUD_JSON_BYTES)
            .await
            .map_err(|_| unconfirmed())?;
        if !belongs(&reply)
            || reply.task_id != task.task_id
            || reply.idempotency_key != task.idempotency_key
        {
            return Err(unconfirmed());
        }
        Ok(json!({
            "cancelled": reply.status == DispatchedTaskStatus::Cancelled,
            "stop_requested": !terminal(&reply.status),
            "task": reply,
        }))
    }
}
