//! Resolve one saved session choice for turns, receipt queries and controls.
//! Only a current-host selection may decline the bail hook.

use agistack_cloud_edge_contracts::{DispatchTaskRequest, DispatchedTaskStatus, ExecutionTarget};
use agistack_plugin_sdk::native::{
    journal::ScopedJournal, EventEnvelope, PrincipalContext, RuntimeError, RuntimeResult,
};
use serde_json::{json, Value};

use super::{device_answer, stable_id, unconfirmed, CloudEdgeClient, RemoteTurn};
use crate::task_dispatcher::{dispatch_identity, terminal, TaskDispatcher};

pub(crate) enum ExecutionRoute<'a> {
    BoundCloud {
        client: &'a CloudEdgeClient,
        principal: PrincipalContext,
        sid: &'a str,
        target: ExecutionTarget,
    },
    DeviceTunnel {
        tasks: &'a TaskDispatcher,
        journal: &'a ScopedJournal,
        sid: &'a str,
        device: String,
    },
}

impl<'a> ExecutionRoute<'a> {
    pub(crate) async fn resolve(
        client: &'a CloudEdgeClient,
        tasks: &'a TaskDispatcher,
        env: &'a EventEnvelope,
        journal: Option<&'a ScopedJournal>,
    ) -> RuntimeResult<Option<Self>> {
        let sid = env.payload["session_id"].as_str().unwrap_or_default();
        if sid.is_empty()
            || env
                .payload
                .get("tenant_id")
                .is_some_and(|value| value.as_str() != Some(env.tenant_id.as_str()))
        {
            return Err(RuntimeError::Other(
                "execution target scope mismatch".into(),
            ));
        }
        let target = client
            .get_session_target(&env.tenant_id, sid, journal)
            .await?;
        match target {
            ExecutionTarget::Local => Ok(None),
            // A web session already runs at the hub. Use the caller's authenticated
            // journal and its device tunnel, even when no outbound binding exists.
            ExecutionTarget::Device { device_id }
                if client.runtime_profile.eq_ignore_ascii_case("cloud") =>
            {
                Ok(Some(Self::DeviceTunnel {
                    tasks,
                    journal: journal.ok_or_else(unconfirmed)?,
                    sid,
                    device: device_id,
                }))
            }
            // An explicitly selected device always goes through the hub, even
            // if its identifier happens to be the desktop's own device ID.
            ExecutionTarget::Cloud | ExecutionTarget::Device { .. } => Ok(Some(Self::BoundCloud {
                client,
                principal: env.to_principal(),
                sid,
                target,
            })),
        }
    }

    pub(crate) async fn turn(self, turn: RemoteTurn<'_>) -> RuntimeResult<Value> {
        let (tasks, journal, sid, device) = match self {
            Self::BoundCloud {
                client,
                principal,
                sid,
                target,
            } => {
                return client
                    .proxy_turn_to_cloud(&principal, sid, &target, turn)
                    .await;
            }
            Self::DeviceTunnel {
                tasks,
                journal,
                sid,
                device,
            } => (tasks, journal, sid, device),
        };
        let target = ExecutionTarget::Device {
            device_id: device.clone(),
        };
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
            device_id: device.clone(),
            prompt: message.into(),
            preset_id: preset_id.map(str::to_owned),
            source_session_id: Some(sid.into()),
            idempotency_key: operation_id.map(|op| {
                format!(
                    "edge-{}",
                    stable_id(json!([p.tenant_id, p.user_id, sid, &target, op]))
                )
            }),
            ..Default::default()
        };
        let (key, id) = dispatch_identity(&p.tenant_id, &p.user_id, &request);
        let task = if let Some(expected) = expected {
            if id != expected {
                return Err(unconfirmed());
            }
            tasks
                .get_task(&p, journal, &id)
                .await?
                .ok_or_else(unconfirmed)?
        } else {
            let write = journal.with_permission("agistack.cloud-edge:dispatch")?;
            tasks.dispatch_task(&p, &write, request).await?
        };
        if task.task_id != id
            || task.idempotency_key != key
            || task.target_device_id != device
            || task.source_session_id.as_deref() != Some(sid)
        {
            return Err(unconfirmed());
        }
        device_answer(sid, operation_id, &target, task)
    }

    pub(crate) async fn control(self, action: &str, message: Option<&str>) -> RuntimeResult<Value> {
        let (tasks, journal, sid, device) = match self {
            Self::BoundCloud {
                client,
                principal,
                sid,
                target,
            } => {
                return client
                    .proxy_control_to_cloud(&principal, sid, &target, action, message)
                    .await;
            }
            Self::DeviceTunnel {
                tasks,
                journal,
                sid,
                device,
            } => (tasks, journal, sid, device),
        };
        if action != "cancel" {
            return Err(RuntimeError::Other("unsupported device control".into()));
        }
        let journal = journal.with_permission("agistack.cloud-edge:dispatch")?;
        let p = journal.bound_principal()?;
        let mut pending = tasks
            .list_tasks(&p, &journal)
            .await?
            .into_iter()
            .filter(|t| {
                t.target_device_id == device
                    && t.source_session_id.as_deref() == Some(sid)
                    && !terminal(&t.status)
            });
        let task = pending.next().ok_or_else(unconfirmed)?;
        if pending.next().is_some() {
            return Err(unconfirmed());
        }
        let reply = tasks.cancel_task(&p, &journal, &task.task_id).await?;
        Ok(json!({
            "cancelled": reply.status == DispatchedTaskStatus::Cancelled,
            "stop_requested": !terminal(&reply.status),
            "task": reply,
        }))
    }
}
