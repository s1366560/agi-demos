//! O(tail) checkpoint-accelerated `snapshot()`, session loading, zero-copy
//! `fork_session*`, and lock-free `HarnessApprovalNotifier`.

use std::sync::Arc;

use agistack_core::agent::projections::SessionProjectionsSnapshot;
use agistack_core::agent::session::{
    SessionEventEnvelope, SessionHeader, SessionLog, SessionPersistencePort,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::runtime::actor_registry::SessionActorRegistry;
use crate::runtime::approval_broker::{ApprovalLedger, ApprovalProjectionNotifier};
use crate::runtime::step_hooks::merge_pending_approvals;
use crate::runtime::HarnessRuntime;
use crate::runtime_types::HarnessEvent;
use crate::session_ops::normalize_tenant_id;

pub(crate) struct HarnessApprovalNotifier {
    pub event_bus: Option<agistack_runtime::HostEventBus>,
    pub actors: Arc<SessionActorRegistry>,
    pub approvals: ApprovalLedger,
    pub events_tx: broadcast::Sender<HarnessEvent>,
    pub persistence: Arc<dyn SessionPersistencePort>,
}

#[async_trait]
impl ApprovalProjectionNotifier for HarnessApprovalNotifier {
    async fn notify_approval_pending(&self, session_id: &str, tenant_id: &str) {
        let Some(slot) = self.actors.get_existing(session_id).await else {
            return;
        };
        let inherited = self
            .persistence
            .read_header(session_id)
            .await
            .ok()
            .flatten()
            .map_or(0, |h| h.inherited_event_count);
        let floor_opt = {
            let reg =
                super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                    .await;
            reg.cached_restore_floor(session_id, inherited)
        };
        let snap_opt = if let Some(floor) = floor_opt {
            if let Ok(tail) = self
                .persistence
                .load_events_range(session_id, floor, None)
                .await
            {
                let mut reg =
                    super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                        .await;
                reg.snapshot_tail(session_id, inherited, floor, &tail).ok()
            } else {
                None
            }
        } else if let Ok(events) = self.persistence.load_events(session_id).await {
            if let Ok(log) = SessionLog::from_events(session_id, events, inherited) {
                let mut reg =
                    super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                        .await;
                reg.snapshot(&log).ok()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(mut snap) = snap_opt {
            merge_pending_approvals(&self.approvals, session_id, &mut snap);
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: session_id.to_string(),
                tenant_id: Some(normalize_tenant_id(tenant_id)),
                snapshot: snap,
            });
        }
    }

    async fn notify_approval_resolved(&self, session_id: &str, tenant_id: &str) {
        let Some(slot) = self.actors.get_existing(session_id).await else {
            return;
        };
        let inherited = self
            .persistence
            .read_header(session_id)
            .await
            .ok()
            .flatten()
            .map_or(0, |h| h.inherited_event_count);
        let floor_opt = {
            let reg =
                super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                    .await;
            reg.cached_restore_floor(session_id, inherited)
        };
        let snap_opt = if let Some(floor) = floor_opt {
            if let Ok(tail) = self
                .persistence
                .load_events_range(session_id, floor, None)
                .await
            {
                let mut reg =
                    super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                        .await;
                reg.snapshot_tail(session_id, inherited, floor, &tail).ok()
            } else {
                None
            }
        } else {
            None
        };
        if let Some(mut snap) = snap_opt {
            merge_pending_approvals(&self.approvals, session_id, &mut snap);
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: session_id.to_string(),
                tenant_id: Some(normalize_tenant_id(tenant_id)),
                snapshot: snap,
            });
        }
    }
}

impl HarnessRuntime {
    pub(crate) async fn broadcast_approval_resolved(&self, session_id: &str, tenant_id: &str) {
        if let Ok(snap) = self.snapshot(session_id).await {
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: session_id.to_string(),
                tenant_id: Some(normalize_tenant_id(tenant_id)),
                snapshot: snap,
            });
        }
    }

    pub async fn list_sessions(&self) -> CoreResult<Vec<String>> {
        self.persistence.list_session_ids().await
    }

    pub fn session_project_id(&self) -> &str {
        self.persistence.session_project_id()
    }

    pub async fn load_session(&self, session_id: &str) -> CoreResult<SessionLog> {
        let events = self.persistence.load_events(session_id).await?;
        let inherited = self
            .persistence
            .read_header(session_id)
            .await?
            .map_or(0, |h| h.inherited_event_count);
        SessionLog::from_events(session_id, events, inherited)
    }

    pub async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: u64,
        end_seq_exclusive: Option<u64>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.persistence
            .load_events_range(session_id, start_seq, end_seq_exclusive)
            .await
    }

    /// Compute session projections in O(tail) time using cached/persisted
    /// `ProjectionCheckpoint` + `load_events_range(session_id, floor, None)`,
    /// automatically falling back to full replay and healing corrupt checkpoints.
    pub async fn snapshot(&self, session_id: &str) -> CoreResult<SessionProjectionsSnapshot> {
        let inherited = self
            .persistence
            .read_header(session_id)
            .await?
            .map_or(0, |h| h.inherited_event_count);
        let slot = self.slot_for(session_id).await;

        let mut floor_opt = {
            let reg =
                super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                    .await;
            reg.cached_restore_floor(session_id, inherited)
        };

        if floor_opt.is_none() {
            if let Some(cp_store) = &self.projection_checkpoints {
                if let Ok(Some(cp)) = cp_store.load_projection_checkpoint(session_id).await {
                    let mut reg = super::plugin_projections::registry(
                        &slot.projections,
                        self.event_bus.as_ref(),
                    )
                    .await;
                    if reg.restore_from_checkpoint(&cp).is_ok() {
                        floor_opt = reg.cached_restore_floor(session_id, inherited);
                    }
                }
            }
        }

        if let Some(floor) = floor_opt {
            let tail = self
                .persistence
                .load_events_range(session_id, floor, None)
                .await?;
            let (snap_res, cp_opt) = {
                let mut reg =
                    super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                        .await;
                let prev_cached_next_seq = reg.cached_next_seq(session_id);
                let snap = reg.snapshot_tail(session_id, inherited, floor, &tail);
                let advanced = snap.as_ref().ok().is_some_and(|s| {
                    let new_next = s.event_count as u64;
                    prev_cached_next_seq.map_or(new_next > 0, |prev| new_next > prev)
                });
                let cp = if advanced && self.projection_checkpoints.is_some() {
                    reg.checkpoint_cached(session_id)
                } else {
                    None
                };
                (snap, cp)
            };
            if let Ok(mut snap) = snap_res {
                if let (Some(cp_store), Some(cp)) = (&self.projection_checkpoints, cp_opt) {
                    let _ = cp_store.save_projection_checkpoint(&cp).await;
                }
                merge_pending_approvals(&self.approvals, session_id, &mut snap);
                return Ok(snap);
            }
        }

        // Full replay fallback (first access, missing/corrupt/legacy checkpoint, or truncation).
        let log = self.load_session(session_id).await?;
        let (mut snap, cp_opt) = {
            let mut reg =
                super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                    .await;
            let snap = reg.snapshot(&log)?;
            let cp = if self.projection_checkpoints.is_some() && !log.events().is_empty() {
                reg.checkpoint(&log).ok()
            } else {
                None
            };
            (snap, cp)
        };
        if let (Some(cp_store), Some(cp)) = (&self.projection_checkpoints, cp_opt) {
            let _ = cp_store.save_projection_checkpoint(&cp).await;
        }
        merge_pending_approvals(&self.approvals, session_id, &mut snap);
        Ok(snap)
    }

    pub async fn fork_session(&self, parent_id: &str, child_id: &str) -> CoreResult<SessionLog> {
        self.fork_session_at_inner(parent_id, child_id, None, None)
            .await
    }

    pub async fn fork_session_for_tenant(
        &self,
        parent_id: &str,
        child_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<SessionLog> {
        self.fork_session_at_for_tenant(parent_id, child_id, None, expected_tenant)
            .await
    }

    pub async fn fork_session_at_for_tenant(
        &self,
        parent_id: &str,
        child_id: &str,
        boundary_seq: Option<u64>,
        expected_tenant: &str,
    ) -> CoreResult<SessionLog> {
        if parent_id == child_id || self.persistence.read_header(child_id).await?.is_some() {
            return Err(CoreError::Storage(format!(
                "session_id '{child_id}' already exists"
            )));
        }
        let ((parent_slot, _parent_guard), (child_slot, _child_guard)) = if parent_id < child_id {
            let p = self.acquire_live_slot(parent_id).await;
            let c = self.acquire_live_slot(child_id).await;
            (p, c)
        } else {
            let c = self.acquire_live_slot(child_id).await;
            let p = self.acquire_live_slot(parent_id).await;
            (p, c)
        };
        let res = self
            .fork_session_at_inner(parent_id, child_id, boundary_seq, Some(expected_tenant))
            .await;
        if res.is_err() {
            if self
                .persistence
                .read_header(child_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(child_id, &child_slot).await;
            }
            if self
                .persistence
                .read_header(parent_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(parent_id, &parent_slot).await;
            }
        }
        res
    }

    pub(crate) async fn fork_session_at_inner(
        &self,
        parent_id: &str,
        child_id: &str,
        boundary_seq: Option<u64>,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SessionLog> {
        let verified_parent = if let Some(exp) = expected_tenant {
            Some(self.verify_session_tenant(parent_id, exp).await?)
        } else {
            self.persistence.read_header(parent_id).await?
        };
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut parent = self.load_session(parent_id).await?;
        if parent.events().is_empty() {
            if let Some(exp) = expected_tenant {
                let _ = self.verify_session_tenant(parent_id, exp).await?;
            }
        }
        let child = parent.fork(child_id, boundary_seq, now_ms)?;
        let inherited = child.inherited_event_count();
        let child_tenant = expected_tenant.map(normalize_tenant_id).or_else(|| {
            verified_parent
                .as_ref()
                .map(|h| normalize_tenant_id(&h.tenant_id))
        });

        let zero_copy_created = if let Some(exp) = expected_tenant {
            self.persistence
                .fork_session_zero_copy_for_tenant(parent_id, exp, child_id, inherited, now_ms)
                .await?
        } else {
            self.persistence
                .fork_session_zero_copy(parent_id, child_id, inherited, now_ms)
                .await?
        };

        if zero_copy_created {
            let tail = &child.events()[inherited as usize..];
            if !tail.is_empty() {
                if let Some(tenant) = child_tenant.as_deref() {
                    self.persistence
                        .append_events_for_tenant(child_id, tenant, tail)
                        .await?;
                } else {
                    self.persistence.append_events(child_id, tail).await?;
                }
            }
        } else {
            let parent_header = if let Some(exp) = expected_tenant {
                Some(self.verify_session_tenant(parent_id, exp).await?)
            } else {
                verified_parent
            };
            let parent_tenant = child_tenant
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let visibility = parent_header
                .as_ref()
                .map(|h| h.visibility.clone())
                .unwrap_or_default();
            let parent_workspace = parent_header
                .as_ref()
                .and_then(|h| h.workspace_root.clone());
            let child_header = SessionHeader {
                visibility,
                session_id: child_id.to_string(),
                tenant_id: parent_tenant.clone(),
                format_version: 3,
                parent_session_id: Some(parent_id.to_string()),
                inherited_event_count: inherited,
                agent_preset: None,
                title: None,
                workspace_root: parent_workspace,
                workspace_binding: parent_header.and_then(|h| h.workspace_binding),
                pinned: false,
                archived: false,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            if expected_tenant.is_some() {
                if !self
                    .persistence
                    .create_header_if_absent(&child_header)
                    .await?
                {
                    return Err(CoreError::Storage(format!(
                        "session_id '{child_id}' already exists"
                    )));
                }
                self.persistence
                    .append_events_for_tenant(child_id, &parent_tenant, child.events())
                    .await?;
            } else {
                self.persistence.write_header(&child_header).await?;
                self.persistence
                    .append_events(child_id, child.events())
                    .await?;
            }
        }
        Ok(child)
    }
}
