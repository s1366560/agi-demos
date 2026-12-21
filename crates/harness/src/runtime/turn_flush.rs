use super::{
    actor_registry::SessionSlot, step_hooks::merge_pending_approvals,
    turn_executor::FlushBroadcast, HarnessRuntime,
};
use crate::{runtime_types::HarnessEvent, session_ops::normalize_tenant_id};
use agistack_core::{agent::session::SessionLog, ports::CoreResult};

impl HarnessRuntime {
    pub(crate) async fn flush_and_broadcast(
        &self,
        slot: &SessionSlot,
        session: &SessionLog,
        ctx: FlushBroadcast<'_>,
    ) -> CoreResult<()> {
        let total = session.event_count();
        let target_persistence = ctx.persistence.unwrap_or(self.persistence.as_ref());
        if ctx.already_persisted < total {
            let delta: Vec<_> = session
                .iter_events_from(ctx.already_persisted)
                .cloned()
                .collect();
            if let Some(expected) = ctx.expected_tenant {
                target_persistence
                    .append_events_for_tenant(ctx.session_id, expected, &delta)
                    .await?;
            } else {
                target_persistence
                    .append_events(ctx.session_id, &delta)
                    .await?;
            }
        } else if let Some(expected) = ctx.expected_tenant {
            let _ = self.verify_session_tenant(ctx.session_id, expected).await?;
        }
        let stamped_tenant = ctx
            .expected_tenant
            .map(normalize_tenant_id)
            .or_else(|| ctx.broadcast_tenant.map(normalize_tenant_id));
        for ev in session.iter_events_from(ctx.already_broadcasted) {
            self.broadcast_event(HarnessEvent::SessionEvent {
                session_id: ctx.session_id.to_string(),
                tenant_id: stamped_tenant.clone(),
                event: ev.clone(),
            });
        }
        let (snap_res, cp_opt) = {
            let mut reg =
                super::plugin_projections::registry(&slot.projections, self.event_bus.as_ref())
                    .await;
            let snap = reg.snapshot(session);
            let cp = self
                .projection_checkpoints
                .as_ref()
                .filter(|_| total > 0)
                .and_then(|_| reg.checkpoint_cached(ctx.session_id));
            (snap, cp)
        };
        if let (Some(cp_store), Some(cp)) = (&self.projection_checkpoints, cp_opt) {
            if let Err(err) = cp_store.save_projection_checkpoint(&cp).await {
                tracing::warn!(
                    session_id = %ctx.session_id,
                    error = %err,
                    "failed to persist projection checkpoint after turn"
                );
            }
        }
        if let Ok(mut snap) = snap_res {
            merge_pending_approvals(&self.approvals, ctx.session_id, &mut snap);
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: ctx.session_id.to_string(),
                tenant_id: stamped_tenant,
                snapshot: snap,
            });
        }
        Ok(())
    }
}
