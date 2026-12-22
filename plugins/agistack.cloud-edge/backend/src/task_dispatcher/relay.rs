//! PG replica handoff. Commands live only in the authenticated owner's
//! journal. The tunnel consumes each command by CAS *before* channel send.
//! A lost response to that commit can cause an unknown outcome, never a retry.
use super::*;
use crate::device_registry::shared::active;
use tokio::time::{sleep, Duration};

const DISPATCH: &str = "edge.dispatch.v1";
const CANCEL: &str = "edge.cancel.v1";

#[derive(Clone, Copy)]
pub(super) enum Action<'a> {
    Send(&'a DeviceTunnelFrame),
    Receipt(&'a str),
    Enqueued,
    Withdraw,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Command {
    connection: String,
    expires_at: i64,
    frame: DeviceTunnelFrame,
}

async fn pending(
    p: &PrincipalContext,
    j: &ScopedJournal,
    task: &DispatchedTaskDto,
) -> RuntimeResult<bool> {
    let q = JournalQuery {
        category: DISPATCH.into(),
        channel: task.task_id.clone(),
        item: task.target_device_id.clone(),
        through: i64::MAX,
        limit: 1,
        ..Default::default()
    };
    Ok(!j.page(&p.tenant_id, &p.user_id, q).await?.is_empty())
}

// Stage in the same transaction as the receipt. The owner revision was
// loaded first, so a replacement, disconnect or competing claim fences us.
pub(super) async fn stage(
    p: &PrincipalContext,
    j: &ScopedJournal,
    task: &DispatchedTaskDto,
    action: Action<'_>,
    batch: &mut JournalBatch,
) -> RuntimeResult<bool> {
    let rev = batch.expected_revision;
    let id = &task.task_id;
    match action {
        Action::Send(frame) => {
            let lease = active(p, j, &task.target_device_id).await?;
            let category = match frame {
                DeviceTunnelFrame::TaskDispatch { .. } => DISPATCH,
                DeviceTunnelFrame::TaskCancel { .. } => CANCEL,
                _ => return Err(invalid()),
            };
            let expires_at = lease.expires_at.min(now_ms() as i64 + 3_000);
            batch.expires_at = Some(expires_at);
            batch.trim.push((category.into(), id.clone(), rev));
            let cmd = Command {
                connection: lease.connection,
                expires_at,
                frame: frame.clone(),
            };
            batch.append.push(JournalEntry {
                category: category.into(),
                channel: id.clone(),
                item: task.target_device_id.clone(),
                seq: rev.checked_add(1).ok_or_else(invalid)?,
                body: serde_json::to_string(&cmd).map_err(|_| invalid())?,
            });
        }
        Action::Receipt(connection) => {
            let lease = active(p, j, &task.target_device_id).await?;
            if lease.connection != connection || pending(p, j, task).await? {
                return Ok(false);
            }
            batch.expires_at = Some(lease.expires_at);
        }
        Action::Withdraw if !pending(p, j, task).await? => return Ok(false),
        _ => {}
    }
    if terminal(&task.status) {
        for category in [DISPATCH, CANCEL] {
            batch.trim.push((category.into(), id.clone(), rev));
        }
    }
    Ok(true)
}

impl TaskDispatcher {
    async fn withdraw(
        &self,
        p: &PrincipalContext,
        j: &ScopedJournal,
        id: &str,
    ) -> RuntimeResult<DispatchedTaskDto> {
        self.update(p, j, id, Action::Withdraw, |prior| {
            let mut r = prior.cloned().ok_or_else(missing)?;
            if r.task.status != DispatchedTaskStatus::Queued {
                return Ok(None);
            }
            r.task.status = DispatchedTaskStatus::Failed;
            r.task.error = Some("DEVICE_NOT_ENQUEUED".into());
            Ok(Some(r))
        })
        .await
        .map(|(task, _)| task)
    }

    pub(super) async fn wait_for_delivery(
        &self,
        p: &PrincipalContext,
        j: &ScopedJournal,
        task: DispatchedTaskDto,
    ) -> RuntimeResult<DispatchedTaskDto> {
        for _ in 0..25 {
            let current = self
                .get_task(p, j, &task.task_id)
                .await?
                .ok_or_else(missing)?;
            if current.status != DispatchedTaskStatus::Queued {
                return Ok(current);
            }
            sleep(Duration::from_millis(100)).await;
        }
        // If the tunnel has already removed the command, the remaining
        // queued receipt is ambiguous. Never record a failure in that case.
        self.withdraw(p, j, &task.task_id).await
    }

    pub async fn drain_commands(
        &self,
        p: &PrincipalContext,
        j: &ScopedJournal,
        device: &str,
        connection: &str,
    ) -> RuntimeResult<()> {
        // A peer can forget or replace a tunnel even when no tasks are queued.
        if !self.devices.has_tunnel(p, device, Some(connection))
            || active(p, j, device).await?.connection != connection
        {
            return Err(missing());
        }
        let query = JournalQuery {
            category: DISPATCH.into(),
            second_category: Some(CANCEL.into()),
            item: device.into(),
            through: i64::MAX,
            limit: 16,
            ..Default::default()
        };
        for row in j.page(&p.tenant_id, &p.user_id, query).await? {
            if row.item != device || !valid_task_id(&row.channel) {
                return Err(invalid());
            }
            let cmd: Command = serde_json::from_str(&row.body).map_err(|_| invalid())?;
            let (rev, body) = j
                .load(&p.tenant_id, &p.user_id)
                .await?
                .ok_or_else(missing)?;
            let lease = active(p, j, device).await?;
            if lease.connection != connection {
                return Err(missing());
            }
            // A command returned by the idle poll may already be gone.
            let q = JournalQuery {
                category: row.category.clone(),
                channel: row.channel.clone(),
                item: device.into(),
                after: row.seq - 1,
                through: row.seq,
                limit: 1,
                ..Default::default()
            };
            if j.page(&p.tenant_id, &p.user_id, q).await?.is_empty() {
                continue;
            }
            let task = self
                .get_task(p, j, &row.channel)
                .await?
                .ok_or_else(missing)?;
            let dispatch = match &cmd.frame {
                DeviceTunnelFrame::TaskDispatch {
                    task_id,
                    idempotency_key,
                    prompt,
                    ..
                } if row.category == DISPATCH
                    && task_id == &task.task_id
                    && task.status == DispatchedTaskStatus::Queued
                    && idempotency_key == &task.idempotency_key
                    && prompt == &task.prompt =>
                {
                    true
                }
                DeviceTunnelFrame::TaskCancel { task_id }
                    if row.category == CANCEL && task_id == &task.task_id =>
                {
                    false
                }
                _ => return Err(invalid()),
            };
            if task.target_device_id != device || terminal(&task.status) {
                return Err(invalid());
            }
            let stale = cmd.connection != connection || cmd.expires_at <= now_ms() as i64;
            if stale && dispatch {
                self.withdraw(p, j, &row.channel).await?;
                continue;
            }
            let batch = JournalBatch {
                body,
                expected_revision: rev,
                trim: vec![(row.category, row.channel, row.seq)],
                expires_at: Some(if stale {
                    lease.expires_at
                } else {
                    lease.expires_at.min(cmd.expires_at)
                }),
                ..Default::default()
            };
            if !j
                .compare_and_append(&p.tenant_id, &p.user_id, batch)
                .await?
            {
                // Per-device order matters: do not overtake a dispatch with a cancel.
                break;
            }
            if stale {
                continue;
            }
            j.check(&p.tenant_id, &p.user_id)?;
            let sent = self
                .devices
                .send_to_device(p, device, Some(connection), cmd.frame)
                .await;
            if dispatch {
                self.mark_enqueued(p, j, task, sent.is_ok()).await?;
            } else {
                sent?;
            }
        }
        Ok(())
    }
}
