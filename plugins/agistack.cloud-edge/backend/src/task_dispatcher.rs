//! Cloud-to-Client task dispatcher and Agent-First tools (`list_user_devices`, `dispatch_device_task`).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_cloud_edge_contracts::{
    DeviceTunnelFrame, DispatchTaskRequest, DispatchedTaskDto, DispatchedTaskStatus,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::device_registry::{now_ms, SharedDeviceRegistry};

pub const TOPIC_TASK_UPDATED: &str = "cloud_edge.task.updated";

/// Manages Cloud-to-Device dispatched tasks with deterministic v5 idempotency keys.
pub(crate) struct TaskDispatcher {
    host: ScopedHostApi,
    devices: SharedDeviceRegistry,
    reservation: tokio::sync::Mutex<()>,
    tasks: RwLock<BTreeMap<String, DispatchedTaskDto>>,
}

impl TaskDispatcher {
    pub fn new(host: ScopedHostApi, devices: SharedDeviceRegistry) -> Self {
        Self {
            host,
            devices,
            reservation: Default::default(),
            tasks: RwLock::new(BTreeMap::new()),
        }
    }

    fn task_storage_key(user_id: &str, task_id: &str) -> String {
        format!("tasks/{user_id}/{task_id}")
    }

    fn compute_idempotency_key(principal: &PrincipalContext, req: &DispatchTaskRequest) -> String {
        if let Some(explicit) = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return explicit.to_string();
        }
        let seed = json!([
            principal.tenant_id,
            principal.user_id,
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

    pub async fn dispatch_task(
        &self,
        principal: &PrincipalContext,
        req: DispatchTaskRequest,
    ) -> RuntimeResult<DispatchedTaskDto> {
        if req.device_id.trim().is_empty() {
            return Err(RuntimeError::Other("device_id must not be empty".into()));
        }
        if req.prompt.trim().is_empty() {
            return Err(RuntimeError::Other("prompt must not be empty".into()));
        }

        let idempotency_key = Self::compute_idempotency_key(principal, &req);
        let identity = json!([principal.tenant_id, principal.user_id, idempotency_key]).to_string();
        let task_id = format!(
            "ctask-{}",
            Uuid::new_v5(&Uuid::NAMESPACE_OID, identity.as_bytes()).simple()
        );
        let key = Self::task_storage_key(&principal.user_id, &task_id);
        let lock = self.reservation.lock().await;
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
        let fingerprint_key = format!("{key}/request");
        if let Some(old) = self.host.storage_get(&principal.tenant_id, &key).await? {
            if self
                .host
                .storage_get(&principal.tenant_id, &fingerprint_key)
                .await?
                != Some(json!(fingerprint))
            {
                return Err(RuntimeError::Other("dispatch request conflict".into()));
            }
            let saved: DispatchedTaskDto = serde_json::from_value(old)
                .map_err(|_| RuntimeError::Other("dispatch receipt invalid".into()))?;
            if saved.tenant_id != principal.tenant_id
                || saved.user_id != principal.user_id
                || saved.task_id != task_id
            {
                return Err(RuntimeError::Other("dispatch receipt conflict".into()));
            }
            let mut guard = self
                .tasks
                .write()
                .map_err(|_| RuntimeError::Other("tasks lock poisoned".into()))?;
            return Ok(guard.entry(task_id).or_insert(saved).clone());
        }
        let now = now_ms();

        let dto = DispatchedTaskDto {
            task_id: task_id.clone(),
            idempotency_key: idempotency_key.clone(),
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            target_device_id: req.device_id.clone(),
            source_session_id: req.source_session_id.clone(),
            remote_session_id: None,
            prompt: req.prompt.clone(),
            status: DispatchedTaskStatus::Dispatched,
            final_text: None,
            error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };

        // Persist intent before the tunnel can observe a dispatch. A queued
        // receipt without an acknowledgement is never a replay permit.
        let mut pending = dto.clone();
        pending.status = DispatchedTaskStatus::Queued;
        self.host
            .storage_set(&principal.tenant_id, &fingerprint_key, json!(fingerprint))
            .await?;
        self.host
            .storage_set(&principal.tenant_id, &key, json!(&pending))
            .await?;
        self.tasks
            .write()
            .map_err(|_| RuntimeError::Other("tasks lock poisoned".into()))?
            .insert(task_id.clone(), pending);
        self.devices.send_to_device(
            principal,
            &req.device_id,
            DeviceTunnelFrame::TaskDispatch {
                task_id: task_id.clone(),
                idempotency_key,
                prompt: req.prompt,
                preset_id: req.preset_id,
                workspace_hint: req.workspace_hint,
                timeout_ms: req.timeout_ms,
            },
        )?;

        self.tasks
            .write()
            .map_err(|_| RuntimeError::Other("tasks lock poisoned".into()))?
            .insert(task_id, dto.clone());
        self.persist_task(&dto).await;
        drop(lock);
        self.publish_task_updated(principal, &dto).await;
        Ok(dto)
    }

    pub async fn handle_task_ack(
        &self,
        principal: &PrincipalContext,
        task_id: &str,
        remote_session_id: String,
    ) {
        let lock = self.reservation.lock().await;
        let updated = if let Ok(mut guard) = self.tasks.write() {
            guard.get_mut(task_id).and_then(|t| {
                if t.tenant_id == principal.tenant_id
                    && t.user_id == principal.user_id
                    && !matches!(
                        t.status,
                        DispatchedTaskStatus::Completed
                            | DispatchedTaskStatus::Failed
                            | DispatchedTaskStatus::Cancelled
                    )
                {
                    t.remote_session_id = Some(remote_session_id);
                    t.status = DispatchedTaskStatus::Running;
                    t.updated_at_ms = now_ms();
                    Some(t.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(dto) = updated {
            self.persist_task(&dto).await;
            drop(lock);
            self.publish_task_updated(principal, &dto).await;
        }
    }

    pub async fn handle_task_completed(
        &self,
        principal: &PrincipalContext,
        task_id: &str,
        final_text: String,
    ) {
        let lock = self.reservation.lock().await;
        let updated = if let Ok(mut guard) = self.tasks.write() {
            guard.get_mut(task_id).and_then(|t| {
                if t.tenant_id == principal.tenant_id
                    && t.user_id == principal.user_id
                    && !matches!(
                        t.status,
                        DispatchedTaskStatus::Completed
                            | DispatchedTaskStatus::Failed
                            | DispatchedTaskStatus::Cancelled
                    )
                {
                    t.status = DispatchedTaskStatus::Completed;
                    t.final_text = Some(final_text);
                    t.updated_at_ms = now_ms();
                    Some(t.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(dto) = updated {
            self.persist_task(&dto).await;
            drop(lock);
            self.publish_task_updated(principal, &dto).await;
        }
    }

    pub async fn handle_task_failed(
        &self,
        principal: &PrincipalContext,
        task_id: &str,
        error: String,
    ) {
        let lock = self.reservation.lock().await;
        let updated = if let Ok(mut guard) = self.tasks.write() {
            guard.get_mut(task_id).and_then(|t| {
                if t.tenant_id == principal.tenant_id
                    && t.user_id == principal.user_id
                    && !matches!(
                        t.status,
                        DispatchedTaskStatus::Completed
                            | DispatchedTaskStatus::Failed
                            | DispatchedTaskStatus::Cancelled
                    )
                {
                    t.status = if error == "AGENT_ABORTED" {
                        DispatchedTaskStatus::Cancelled
                    } else {
                        DispatchedTaskStatus::Failed
                    };
                    t.error = Some(error);
                    t.updated_at_ms = now_ms();
                    Some(t.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(dto) = updated {
            self.persist_task(&dto).await;
            drop(lock);
            self.publish_task_updated(principal, &dto).await;
        }
    }

    pub async fn cancel_task(
        &self,
        principal: &PrincipalContext,
        task_id: &str,
    ) -> RuntimeResult<DispatchedTaskDto> {
        let _lock = self.reservation.lock().await;
        let target = self
            .get_task(principal, task_id)?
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
        task_id: &str,
        call_id: String,
        decision: String,
    ) -> RuntimeResult<()> {
        let target = self
            .get_task(principal, task_id)?
            .ok_or_else(|| RuntimeError::Other(format!("dispatched task '{task_id}' not found")))?;
        self.devices.send_to_device(
            principal,
            &target.target_device_id,
            DeviceTunnelFrame::TaskApprovalResolve {
                task_id: task_id.to_string(),
                call_id,
                decision,
            },
        )
    }

    pub fn get_task(
        &self,
        principal: &PrincipalContext,
        task_id: &str,
    ) -> RuntimeResult<Option<DispatchedTaskDto>> {
        let guard = self
            .tasks
            .read()
            .map_err(|_| RuntimeError::Other("tasks lock poisoned".into()))?;
        Ok(guard.get(task_id).and_then(|t| {
            if t.tenant_id == principal.tenant_id && t.user_id == principal.user_id {
                Some(t.clone())
            } else {
                None
            }
        }))
    }

    pub fn list_tasks(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<DispatchedTaskDto>> {
        let guard = self
            .tasks
            .read()
            .map_err(|_| RuntimeError::Other("tasks lock poisoned".into()))?;
        let mut out: Vec<DispatchedTaskDto> = guard
            .values()
            .filter(|t| t.tenant_id == principal.tenant_id && t.user_id == principal.user_id)
            .cloned()
            .collect();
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

    async fn persist_task(&self, dto: &DispatchedTaskDto) {
        if let Ok(val) = serde_json::to_value(dto) {
            let _ = self
                .host
                .storage_set(
                    &dto.tenant_id,
                    &Self::task_storage_key(&dto.user_id, &dto.task_id),
                    val,
                )
                .await;
        }
    }

    async fn publish_task_updated(&self, principal: &PrincipalContext, dto: &DispatchedTaskDto) {
        let _ = self
            .host
            .events_publish(principal, TOPIC_TASK_UPDATED, json!({ "task": dto }))
            .await;
    }
}

pub(crate) type SharedTaskDispatcher = Arc<TaskDispatcher>;
