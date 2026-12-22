//! Cloud-to-Client task dispatcher and Agent-First tools (`list_user_devices`, `dispatch_device_task`).

use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};
use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_cloud_edge_contracts::{
    DeviceTunnelFrame, DispatchTaskRequest, DispatchedTaskDto, DispatchedTaskStatus,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::device_registry::{now_ms, SharedDeviceRegistry};

mod relay;
use relay::Action;

pub const TOPIC_TASK_UPDATED: &str = "cloud_edge.task.updated";

const PENDING: &str = "edge.pending.v1";
const CATEGORY: &str = "edge.task.v1";

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct Receipt {
    task: DispatchedTaskDto,
    fingerprint: String,
}
fn missing() -> RuntimeError {
    RuntimeError::Other("dispatch receipt unavailable".into())
}
fn invalid() -> RuntimeError {
    RuntimeError::Other("dispatch receipt invalid".into())
}

fn decode(p: &PrincipalContext, row: &JournalEntry) -> RuntimeResult<Receipt> {
    let r: Receipt = serde_json::from_str(&row.body).map_err(|_| invalid())?;
    if r.task.tenant_id != p.tenant_id
        || r.task.user_id != p.user_id
        || r.task.task_id != row.channel
        || r.task.target_device_id != row.item
        || r.fingerprint.is_empty()
    {
        return Err(invalid());
    }
    Ok(r)
}

pub(crate) fn valid_task_id(id: &str) -> bool {
    id.strip_prefix("ctask-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

pub(crate) fn terminal(s: &DispatchedTaskStatus) -> bool {
    matches!(
        s,
        DispatchedTaskStatus::Completed
            | DispatchedTaskStatus::Failed
            | DispatchedTaskStatus::Cancelled
    )
}

fn is_waiting_approval_wire_frame(topic: &str, payload: &Value) -> bool {
    if topic == "wire.projection" {
        let target = payload.get("snapshot").unwrap_or(payload);
        let has_hitl = target
            .get("pending_hitl_calls")
            .or_else(|| target.get("pending_approvals"))
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let awaiting = target
            .get("last_turn_end_reason")
            .or_else(|| target.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s == "awaiting_human" || s == "awaiting_approval");
        return has_hitl || awaiting;
    }
    if topic == "wire.session_event" {
        let event = payload.get("event").unwrap_or(payload);
        let inner = event.get("payload").unwrap_or(event);
        let reason = payload
            .get("reason")
            .or_else(|| event.get("reason"))
            .or_else(|| inner.get("reason"))
            .or_else(|| inner.get("data").and_then(|d| d.get("reason")))
            .and_then(Value::as_str);
        if matches!(reason, Some("awaiting_human" | "awaiting_approval")) {
            return true;
        }
        let kind = payload
            .get("kind")
            .or_else(|| payload.get("type"))
            .or_else(|| event.get("kind"))
            .or_else(|| event.get("event_type"))
            .or_else(|| inner.get("type"))
            .and_then(Value::as_str);
        return matches!(
            kind,
            Some("approval_requested" | "hitl_requested" | "human_approval_requested")
        );
    }
    false
}

fn is_resumed_running_wire_frame(topic: &str, payload: &Value) -> bool {
    if topic == "wire.stream_frame" {
        return true;
    }
    if topic == "wire.projection" {
        let target = payload.get("snapshot").unwrap_or(payload);
        let awaiting = target
            .get("last_turn_end_reason")
            .or_else(|| target.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|s| s == "awaiting_human" || s == "awaiting_approval");
        let empty_hitl = !awaiting
            && target
                .get("pending_hitl_calls")
                .or_else(|| target.get("pending_approvals"))
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty);
        let running = target
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "running" || s == "streaming");
        return empty_hitl || running;
    }
    false
}

fn compute_idempotency_key(tenant: &str, user: &str, req: &DispatchTaskRequest) -> String {
    if let Some(explicit) = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return explicit.to_string();
    }
    let seed = json!([
        tenant,
        user,
        req.device_id,
        req.source_session_id,
        req.prompt,
        req.preset_id,
        req.workspace_hint,
        req.timeout_ms
    ])
    .to_string();
    format!(
        "edge-task-v1-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, seed.as_bytes())
    )
}

pub(crate) fn dispatch_identity(
    tenant: &str,
    user: &str,
    req: &DispatchTaskRequest,
) -> (String, String) {
    let idempotency_key = compute_idempotency_key(tenant, user, req);
    let identity = json!([tenant, user, idempotency_key]).to_string();
    let task_id = format!(
        "ctask-{}",
        Uuid::new_v5(&Uuid::NAMESPACE_OID, identity.as_bytes()).simple()
    );
    (idempotency_key, task_id)
}

/// Manages Cloud-to-Device dispatched tasks with deterministic v5 idempotency keys.
pub(crate) struct TaskDispatcher {
    host: ScopedHostApi,
    devices: SharedDeviceRegistry,
}

impl TaskDispatcher {
    pub fn new(host: ScopedHostApi, devices: SharedDeviceRegistry) -> Self {
        Self { host, devices }
    }

    fn task_storage_key(user_id: &str, task_id: &str) -> String {
        format!("tasks/{user_id}/{task_id}")
    }

    pub async fn dispatch_task(
        &self,
        principal: &PrincipalContext,
        journal: &ScopedJournal,
        req: DispatchTaskRequest,
    ) -> RuntimeResult<DispatchedTaskDto> {
        if req.device_id.trim().is_empty() {
            return Err(RuntimeError::Other("device_id must not be empty".into()));
        }
        if req.prompt.trim().is_empty() {
            return Err(RuntimeError::Other("prompt must not be empty".into()));
        }

        let (idempotency_key, task_id) =
            dispatch_identity(&principal.tenant_id, &principal.user_id, &req);
        let fingerprint = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            json!([
                req.device_id,
                req.source_session_id,
                req.prompt,
                req.preset_id,
                req.workspace_hint,
                req.timeout_ms
            ])
            .to_string()
            .as_bytes(),
        )
        .to_string();
        let now = now_ms();
        let intent = Receipt {
            fingerprint,
            task: DispatchedTaskDto {
                task_id: task_id.clone(),
                idempotency_key: idempotency_key.clone(),
                tenant_id: principal.tenant_id.clone(),
                user_id: principal.user_id.clone(),
                target_device_id: req.device_id.clone(),
                source_session_id: req.source_session_id.clone(),
                remote_session_id: None,
                prompt: req.prompt.clone(),
                status: DispatchedTaskStatus::Queued,
                final_text: None,
                error: None,
                created_at_ms: now,
                updated_at_ms: now,
            },
        };

        let frame = DeviceTunnelFrame::TaskDispatch {
            task_id: task_id.clone(),
            idempotency_key: idempotency_key.clone(),
            prompt: req.prompt,
            preset_id: req.preset_id,
            workspace_hint: req.workspace_hint,
            timeout_ms: req.timeout_ms,
        };
        // Only the CAS winner may enqueue. An intent left by a crash, even
        // between commit and send, is not evidence that the device did nothing.
        let (saved, won) = self
            .update(
                principal,
                journal,
                &task_id,
                Action::Send(&frame),
                |prior| {
                    if let Some(previous) = prior {
                        if previous.fingerprint != intent.fingerprint
                            || previous.task.idempotency_key != idempotency_key
                        {
                            return Err(RuntimeError::Other("dispatch request conflict".into()));
                        }
                        return Ok(None);
                    }
                    if !journal.shared_scheduling()
                        && !self.devices.has_tunnel(principal, &req.device_id, None)
                    {
                        return Err(RuntimeError::Other("target device offline".into()));
                    }
                    Ok(Some(intent.clone()))
                },
            )
            .await?;
        if !won {
            return Ok(saved);
        }
        if journal.shared_scheduling() {
            return self.wait_for_delivery(principal, journal, saved).await;
        }
        journal.check(&principal.tenant_id, &principal.user_id)?;
        let enqueued = self
            .devices
            .send_to_device(principal, &req.device_id, None, frame)
            .is_ok();
        self.mark_enqueued(principal, journal, saved, enqueued)
            .await
    }

    // A synchronous channel refusal proves non-delivery. A lost socket
    // after enqueue must remain open for authenticated receipt recovery.
    async fn mark_enqueued(
        &self,
        principal: &PrincipalContext,
        journal: &ScopedJournal,
        saved: DispatchedTaskDto,
        enqueued: bool,
    ) -> RuntimeResult<DispatchedTaskDto> {
        self.update(
            principal,
            journal,
            &saved.task_id,
            Action::Enqueued,
            |prior| {
                let mut current = prior.cloned().ok_or_else(missing)?;
                if current.task.status != DispatchedTaskStatus::Queued {
                    return Ok(None);
                }
                if enqueued {
                    current.task.status = DispatchedTaskStatus::Dispatched;
                } else {
                    current.task.status = DispatchedTaskStatus::Failed;
                    current.task.error = Some("DEVICE_NOT_ENQUEUED".into());
                }
                Ok(Some(current))
            },
        )
        .await
        .map(|(task, _)| task)
        .or_else(|err| {
            if !enqueued {
                return Err(err);
            }
            // The reservation is durable and the device may already be running.
            // Preserve its query key without claiming delivery or sending again.
            journal.check(&principal.tenant_id, &principal.user_id)?;
            tracing::warn!("could not persist device dispatch status");
            Ok(saved)
        })
    }

    /// Read the owner revision *before* the task. On a competing update,
    /// re-evaluate the transition against the new head, including terminality.
    async fn update(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
        id: &str,
        action: Action<'_>,
        next: impl Fn(Option<&Receipt>) -> RuntimeResult<Option<Receipt>>,
    ) -> RuntimeResult<(DispatchedTaskDto, bool)> {
        for _ in 0..16 {
            let (rev, body) = journal
                .load(&p.tenant_id, &p.user_id)
                .await?
                .unwrap_or((0, "{}".into()));
            let prior = self.receipt(p, journal, id).await?;
            let Some(mut current) = next(prior.as_ref())? else {
                return Ok((prior.ok_or_else(missing)?.task, false));
            };
            current.task.updated_at_ms = now_ms().max(current.task.updated_at_ms);
            let mut batch = JournalBatch {
                expected_revision: rev,
                body,
                append: vec![JournalEntry {
                    category: CATEGORY.into(),
                    seq: rev.checked_add(1).ok_or_else(invalid)?,
                    channel: id.into(),
                    item: current.task.target_device_id.clone(),
                    body: serde_json::to_string(&current).map_err(|_| invalid())?,
                }],
                ..Default::default()
            };
            // A small transactional secondary index avoids replaying or
            // scanning historical prompts on every device reconnect.
            if terminal(&current.task.status) {
                batch.trim.push((PENDING.into(), id.into(), rev));
            } else if prior.is_none() {
                batch.append.push(JournalEntry {
                    category: PENDING.into(),
                    seq: rev.checked_add(1).ok_or_else(invalid)?,
                    channel: id.into(),
                    item: current.task.target_device_id.clone(),
                    body: "{}".into(),
                });
            }
            if journal.shared_scheduling()
                && !relay::stage(p, journal, &current.task, action, &mut batch).await?
            {
                return Ok((prior.ok_or_else(missing)?.task, false));
            }
            if journal
                .compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                if journal.shared_scheduling() && matches!(action, Action::Send(_)) {
                    // Only the WebSocket drains commands, so an HTTP fast path
                    // cannot deliver a cancellation ahead of its dispatch.
                    if let Some(wake) =
                        self.devices
                            .tunnel_waker(p, &current.task.target_device_id, None)
                    {
                        wake.notify_one();
                    }
                } else if current.task.status != DispatchedTaskStatus::Queued {
                    self.publish_task_updated(p, &current.task).await;
                }
                return Ok((current.task, true));
            }
        }
        Err(RuntimeError::Other("dispatch journal busy".into()))
    }

    /// Send bounded, read-only receipt lookups exclusively to the registered
    /// device. Resume the pending index scan on its next heartbeat.
    pub async fn query_pending(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
        device: &str,
        connection: &str,
        after: i64,
    ) -> RuntimeResult<i64> {
        if device.is_empty() {
            return Err(invalid());
        }
        let query = JournalQuery {
            category: PENDING.into(),
            item: device.into(),
            after,
            through: i64::MAX,
            limit: 32,
            ..Default::default()
        };
        let rows = journal.page(&p.tenant_id, &p.user_id, query).await?;
        let mut cursor = 0;
        for row in &rows {
            if row.item != device || !valid_task_id(&row.channel) {
                return Err(invalid());
            }
            self.devices.send_to_device(
                p,
                device,
                Some(connection),
                DeviceTunnelFrame::TaskReceiptQuery {
                    task_id: row.channel.clone(),
                },
            )?;
            cursor = row.seq;
        }
        Ok(if rows.len() == 32 { cursor } else { 0 })
    }

    pub async fn apply_frame(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
        device: &str,
        connection: &str,
        frame: &DeviceTunnelFrame,
    ) -> RuntimeResult<()> {
        let (DeviceTunnelFrame::TaskAck { task_id, .. }
        | DeviceTunnelFrame::TaskWireFrame { task_id, .. }
        | DeviceTunnelFrame::TaskPaused { task_id, .. }
        | DeviceTunnelFrame::TaskCompleted { task_id, .. }
        | DeviceTunnelFrame::TaskFailed { task_id, .. }) = frame
        else {
            return Ok(());
        };
        self.update(p, journal, task_id, Action::Receipt(connection), |prior| {
            let mut current = prior.cloned().ok_or_else(missing)?;
            let t = &mut current.task;
            if t.target_device_id != device
                || !self.devices.has_tunnel(p, device, Some(connection))
                || terminal(&t.status)
            {
                return Ok(None);
            }
            match frame {
                DeviceTunnelFrame::TaskAck {
                    remote_session_id, ..
                } if !remote_session_id.trim().is_empty()
                    && (t.remote_session_id.is_none()
                        || (t.remote_session_id.as_ref() == Some(remote_session_id)
                            && t.status == DispatchedTaskStatus::Running
                            && t.error.as_deref() == Some("AGENT_COMPLETION_UNCONFIRMED"))) =>
                {
                    t.error = None;
                    t.remote_session_id = Some(remote_session_id.clone());
                    t.status = DispatchedTaskStatus::Running;
                }
                DeviceTunnelFrame::TaskWireFrame { topic, payload, .. } => {
                    if t.status == DispatchedTaskStatus::WaitingIntervention {
                        return Ok(None);
                    }
                    if is_waiting_approval_wire_frame(topic, payload) {
                        if t.status == DispatchedTaskStatus::WaitingApproval {
                            return Ok(None);
                        }
                        t.status = DispatchedTaskStatus::WaitingApproval;
                    } else if t.status == DispatchedTaskStatus::WaitingApproval
                        && is_resumed_running_wire_frame(topic, payload)
                    {
                        t.status = DispatchedTaskStatus::Running;
                    } else {
                        return Ok(None);
                    }
                }
                DeviceTunnelFrame::TaskPaused {
                    remote_session_id,
                    code,
                    ..
                } if !remote_session_id.trim().is_empty()
                    && t.remote_session_id
                        .as_ref()
                        .is_none_or(|id| id == remote_session_id)
                    && matches!(
                        code.as_str(),
                        "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED" | "AWAITING_HUMAN"
                    ) =>
                {
                    if t.status == DispatchedTaskStatus::WaitingIntervention
                        && t.error.as_ref() == Some(code)
                    {
                        return Ok(None);
                    }
                    t.remote_session_id = Some(remote_session_id.clone());
                    t.status = DispatchedTaskStatus::WaitingIntervention;
                    t.error = Some(code.clone());
                }
                DeviceTunnelFrame::TaskCompleted { final_text, .. } => {
                    t.status = DispatchedTaskStatus::Completed;
                    t.error = None;
                    t.final_text = Some(final_text.clone());
                }
                DeviceTunnelFrame::TaskFailed { error, .. }
                    if error == "AGENT_COMPLETION_UNCONFIRMED" =>
                {
                    // Loss of the local Agent response leaves the outcome open.
                    if t.error.as_ref() == Some(error)
                        || t.status == DispatchedTaskStatus::WaitingIntervention
                    {
                        return Ok(None);
                    }
                    t.error = Some(error.clone());
                }
                DeviceTunnelFrame::TaskFailed { error, .. } => {
                    t.status = if error == "AGENT_ABORTED" {
                        DispatchedTaskStatus::Cancelled
                    } else {
                        DispatchedTaskStatus::Failed
                    };
                    t.error = Some(error.clone());
                }
                _ => return Ok(None),
            }
            Ok(Some(current))
        })
        .await?;
        Ok(())
    }

    async fn receipt(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
        id: &str,
    ) -> RuntimeResult<Option<Receipt>> {
        if !valid_task_id(id) {
            return Ok(None);
        }
        let query = JournalQuery {
            category: CATEGORY.into(),
            channel: id.into(),
            through: i64::MAX,
            reverse: true,
            limit: 1,
            ..Default::default()
        };
        if let Some(row) = journal.page(&p.tenant_id, &p.user_id, query).await?.first() {
            if row.channel != id {
                return Err(invalid());
            }
            return decode(p, row).map(Some);
        }
        // Existing 0.2.0 receipts are replay barriers even when upgrading
        // mid-dispatch. Never silently replace a partial or corrupt receipt.
        let key = Self::task_storage_key(&p.user_id, id);
        let Some(old) = self.host.storage_get(&p.tenant_id, &key).await? else {
            return Ok(None);
        };
        let task: DispatchedTaskDto = serde_json::from_value(old).map_err(|_| invalid())?;
        if task.task_id != id || task.tenant_id != p.tenant_id || task.user_id != p.user_id {
            return Err(invalid());
        }
        let fingerprint = self
            .host
            .storage_get(&p.tenant_id, &format!("{key}/request"))
            .await?
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(invalid)?;
        journal.check(&p.tenant_id, &p.user_id)?;
        Ok(Some(Receipt { task, fingerprint }))
    }

    pub async fn cancel_task(
        &self,
        principal: &PrincipalContext,
        journal: &ScopedJournal,
        task_id: &str,
    ) -> RuntimeResult<DispatchedTaskDto> {
        if journal.shared_scheduling() {
            let cancel = DeviceTunnelFrame::TaskCancel {
                task_id: task_id.into(),
            };
            return self
                .update(
                    principal,
                    journal,
                    task_id,
                    Action::Send(&cancel),
                    |prior| {
                        let current = prior.ok_or_else(missing)?;
                        Ok((!terminal(&current.task.status)).then(|| current.clone()))
                    },
                )
                .await
                .map(|(task, _)| task);
        }
        let target = self
            .get_task(principal, journal, task_id)
            .await?
            .ok_or_else(|| RuntimeError::Other(format!("dispatched task '{task_id}' not found")))?;
        if !matches!(
            target.status,
            DispatchedTaskStatus::Completed
                | DispatchedTaskStatus::Cancelled
                | DispatchedTaskStatus::Failed
        ) {
            self.devices.send_to_device(
                principal,
                &target.target_device_id,
                None,
                DeviceTunnelFrame::TaskCancel {
                    task_id: task_id.to_string(),
                },
            )?;
        }
        // The remote terminal frame, not a successful enqueue, confirms cancellation.
        Ok(target)
    }

    pub async fn resolve_approval(
        &self,
        principal: &PrincipalContext,
        journal: &ScopedJournal,
        task_id: &str,
        _call_id: String,
        _decision: String,
    ) -> RuntimeResult<()> {
        self.get_task(principal, journal, task_id)
            .await?
            .ok_or_else(missing)?;
        // The current tunnel protocol carries neither the original approval
        // challenge nor a confirmed decision receipt. A caller-provided
        // call id and a running/paused task do not establish either fact.
        Err(RuntimeError::Other(
            "resolve the approval on the target device".into(),
        ))
    }

    pub async fn get_task(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
        id: &str,
    ) -> RuntimeResult<Option<DispatchedTaskDto>> {
        Ok(self.receipt(p, journal, id).await?.map(|r| r.task))
    }

    pub async fn list_tasks(
        &self,
        p: &PrincipalContext,
        journal: &ScopedJournal,
    ) -> RuntimeResult<Vec<DispatchedTaskDto>> {
        let mut current = BTreeMap::new();
        let mut through = i64::MAX;
        loop {
            let query = JournalQuery {
                category: CATEGORY.into(),
                through,
                reverse: true,
                limit: 256,
                ..Default::default()
            };
            let rows = journal.page(&p.tenant_id, &p.user_id, query).await?;
            for row in &rows {
                current
                    .entry(row.channel.clone())
                    .or_insert(decode(p, row)?.task);
                through = row.seq.saturating_sub(1);
            }
            if rows.len() < 256 {
                break;
            }
        }
        let mut out: Vec<_> = current.into_values().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(out)
    }

    pub fn tool_definitions() -> Vec<Value> {
        vec![
            json!({
                "plugin_id": crate::CLOUD_EDGE_PLUGIN_ID,
                "name": "list_user_devices",
                "description": "List all logged-in devices (Desktop and Web) belonging to the current user, including online status, OS/arch, workspaces, and capabilities.",
                "input_schema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                },
                "read_only": true,
                "mutating": false,
                "elevated": false
            }),
            json!({
                "plugin_id": crate::CLOUD_EDGE_PLUGIN_ID,
                "name": "dispatch_device_task",
                "description": "Dispatch an agent task from Cloud to one of the current user's online client devices (e.g. their Desktop workstation) and return the dispatched task record.",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target online device_id from list_user_devices" },
                        "prompt": { "type": "string", "description": "Clear instruction for the remote device agent to execute" },
                        "workspace_hint": { "type": "string", "description": "Optional workspace path or label hint on the target device" },
                        "timeout_ms": { "type": "integer", "description": "Optional timeout in milliseconds" }
                    },
                    "required": ["device_id", "prompt"],
                    "additionalProperties": false
                },
                "read_only": false,
                "mutating": true,
                "elevated": false
            }),
        ]
    }

    async fn publish_task_updated(&self, principal: &PrincipalContext, dto: &DispatchedTaskDto) {
        let _ = self
            .host
            .events_publish(principal, TOPIC_TASK_UPDATED, json!({ "task": dto }))
            .await;
    }
}

pub(crate) type SharedTaskDispatcher = Arc<TaskDispatcher>;

#[cfg(test)]
mod wire_frame_tests {
    use super::*;

    #[test]
    fn canonical_projection_and_session_event_trigger_waiting_approval() {
        let proj = json!({
            "wire": "projection",
            "session_id": "remote-s1",
            "snapshot": {
                "pending_hitl_calls": ["call_edge_1"],
                "last_turn_end_reason": "awaiting_human"
            }
        });
        assert!(is_waiting_approval_wire_frame("wire.projection", &proj));
        assert!(!is_resumed_running_wire_frame("wire.projection", &proj));

        let ev = json!({
            "wire": "session_event",
            "session_id": "remote-s1",
            "event": {
                "event_type": "turn_end",
                "payload": {
                    "type": "turn_end",
                    "data": { "turn": 1, "reason": "awaiting_human" }
                }
            }
        });
        assert!(is_waiting_approval_wire_frame("wire.session_event", &ev));
    }

    #[test]
    fn cleared_projection_and_stream_frame_resume_running() {
        let cleared = json!({
            "wire": "projection",
            "session_id": "remote-s1",
            "snapshot": {
                "pending_hitl_calls": [],
                "last_turn_end_reason": "completed"
            }
        });
        assert!(!is_waiting_approval_wire_frame("wire.projection", &cleared));
        assert!(is_resumed_running_wire_frame("wire.projection", &cleared));
        assert!(is_resumed_running_wire_frame(
            "wire.stream_frame",
            &json!({"wire": "stream_frame"})
        ));
    }
}
