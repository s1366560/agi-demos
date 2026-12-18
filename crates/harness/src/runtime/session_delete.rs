//! Deadlock-free, starvation-resistant, cross-tenant-safe session deletion
//! (`delete_session` and `delete_session_for_tenant`) on `HarnessRuntime`.

use std::sync::Arc;

use agistack_core::ports::CoreResult;
use tokio::sync::OwnedMutexGuard;

use crate::runtime::actor_registry::{PendingDeleteGuard, SessionSlot, SlotLockGuard};
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

enum DeleteSlotWaitOutcome {
    Acquired(OwnedMutexGuard<()>),
    SlotRotated,
    HeaderMissing,
    TenantMismatch,
}

impl HarnessRuntime {
    async fn clear_session_runtime_state(
        &self,
        session_id: &str,
        slot: &Arc<SessionSlot>,
        expected_tenant: Option<&str>,
    ) {
        self.audit.remove_session(session_id);
        self.approvals.clear_session(session_id);
        self.fs_observations.clear_session(session_id);
        self.repeat_tool_policy.clear_session(session_id);
        self.subagents
            .on_session_deleted_for_tenant(self, session_id, expected_tenant)
            .await;
        let rest = slot.inbox.drain_all();
        self.ack_durable_inbox_items(&rest).await;
        slot.mark_deleted();
        slot.projections.lock().await.remove_session(session_id);
        if let Some(cp_store) = &self.projection_checkpoints {
            let _ = cp_store.delete_projection_checkpoint(session_id).await;
        }
        if let Some(durable_inbox) = &self.durable_inbox {
            let _ = durable_inbox.delete_session(session_id).await;
        }
    }

    async fn publish_session_deleted(&self, session_id: &str, tenant_id: &str) {
        if let Some(bus) = &self.event_bus {
            let normalized = normalize_tenant_id(tenant_id);
            let principal = crate::event_bridge::session_tool_principal(&normalized, session_id);
            let env = agistack_runtime::EventEnvelope::new(
                crate::event_contracts::TOPIC_AGENT_SESSION_DELETED,
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                &principal,
                serde_json::json!({
                    "session_id": session_id,
                    "tenant_id": normalized,
                }),
            );
            bus.publish(env).await;
        }
    }

    /// Acquire the live `SlotLockGuard` for `session_id` without deadlocking
    /// against inline `ApprovalBroker` waits or starving behind queued turns.
    ///
    /// Returns `Ok(Some((slot, turn_guard, pending_delete)))` with tuple order
    /// chosen so callers binding `let (slot, _turn_guard, _pending_delete)` drop
    /// `_pending_delete` BEFORE `_turn_guard` (ensuring any turn woken after a
    /// transient DB error sees clean `pending_deletes`).
    async fn acquire_live_slot_for_delete(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<Option<(Arc<SessionSlot>, SlotLockGuard, PendingDeleteGuard)>> {
        loop {
            // 1. Fail-closed pre-check BEFORE touching the actor registry so cross-tenant
            //    or missing deletes never allocate zombie slots or touch another tenant.
            if let Some(target) = expected_tenant {
                match self.persistence.read_header(session_id).await? {
                    Some(hdr) if normalize_tenant_id(&hdr.tenant_id) == target => {}
                    _ => return Ok(None),
                }
            }

            let slot = self.slot_for(session_id).await;
            let pending_delete = SessionSlot::begin_pending_delete(&slot, expected_tenant);

            // 2. Idle fast path: acquire immediately without creating a pinned waiter
            //    or performing redundant cancel checks (`clear_session_runtime_state`
            //    handles any idle background subagents and pending approvals).
            if let Some(guard) = SessionSlot::try_lock_slot(&slot) {
                if self.actors.is_current_slot(session_id, &slot).await {
                    slot.touch();
                    return Ok(Some((slot, guard, pending_delete)));
                }
                drop(guard);
                drop(pending_delete);
                continue;
            }

            // 3. Contended path: pin `lock_owned()` ONCE for this `slot` inside a
            //    nested block so:
            //    (a) `select!` keeps our exact FIFO queue position across every
            //        `slot_rx.changed()` re-cancel wakeup (zero starvation);
            //    (b) on early exit / `?` / cancel / panic, `lock_fut` drops FIRST
            //        (releasing any granted permit) and `pending_delete` drops SECOND
            //        (decrementing pending_deletes + calling `notify_lock_released()`).
            let outcome = {
                let mut slot_rx = slot.subscribe_inbox_state();
                let lock_fut = Arc::clone(&slot.lock).lock_owned();
                tokio::pin!(lock_fut);

                loop {
                    // Snapshot watch state BEFORE ownership check & cancel (zero lost wakeups).
                    // Copy immediately so `watch::Ref` is never held across `.await`.
                    let _st = *slot_rx.borrow_and_update();

                    if let Some(target) = expected_tenant {
                        match self.persistence.read_header(session_id).await? {
                            Some(hdr) if normalize_tenant_id(&hdr.tenant_id) == target => {}
                            None => break DeleteSlotWaitOutcome::HeaderMissing,
                            Some(_) => break DeleteSlotWaitOutcome::TenantMismatch,
                        }
                    }

                    if !self.actors.is_current_slot(session_id, &slot).await {
                        break DeleteSlotWaitOutcome::SlotRotated;
                    }

                    match expected_tenant {
                        Some(target) => {
                            let _ = self.cancel_session_for_tenant(session_id, target).await;
                        }
                        None => {
                            let _ = self.cancel_session(session_id).await;
                        }
                    }

                    tokio::select! {
                        biased;
                        guard = &mut lock_fut => {
                            break DeleteSlotWaitOutcome::Acquired(guard);
                        }
                        changed = slot_rx.changed() => {
                            if changed.is_err() {
                                break DeleteSlotWaitOutcome::SlotRotated;
                            }
                        }
                    }
                }
            };

            match outcome {
                DeleteSlotWaitOutcome::Acquired(owned_guard) => {
                    let lock_guard = SlotLockGuard::from_owned(Arc::clone(&slot), owned_guard);
                    if self.actors.is_current_slot(session_id, &slot).await {
                        slot.touch();
                        return Ok(Some((slot, lock_guard, pending_delete)));
                    }
                    drop(lock_guard);
                    drop(pending_delete);
                }
                DeleteSlotWaitOutcome::SlotRotated => {
                    drop(pending_delete);
                }
                DeleteSlotWaitOutcome::TenantMismatch => {
                    drop(pending_delete);
                    return Ok(None);
                }
                DeleteSlotWaitOutcome::HeaderMissing => {
                    // `lock_fut` is already dropped; drop `pending_delete` before checking
                    // for a freshly allocated zombie slot.
                    drop(pending_delete);
                    if let Some(_g) = SessionSlot::try_lock_slot(&slot) {
                        if self.actors.is_current_slot(session_id, &slot).await
                            && self.persistence.read_header(session_id).await?.is_none()
                        {
                            slot.mark_deleted();
                            self.evict_slot_if_current(session_id, &slot).await;
                        }
                    }
                    return Ok(None);
                }
            }
        }
    }

    pub async fn delete_session(&self, session_id: &str) -> CoreResult<bool> {
        let Some((slot, _turn_guard, _pending_delete)) =
            self.acquire_live_slot_for_delete(session_id, None).await?
        else {
            return Ok(false);
        };
        let tenant_id = self
            .persistence
            .read_header(session_id)
            .await?
            .map(|h| normalize_tenant_id(&h.tenant_id))
            .unwrap_or_else(|| "default".to_string());
        self.approvals.clear_session(session_id);
        let removed = self.persistence.delete_session(session_id).await?;
        self.clear_session_runtime_state(session_id, &slot, None)
            .await;
        if removed {
            if let Ok(Some(spill)) = self.spill_for_tenant(&tenant_id) {
                let _ = spill.delete_session_spills(session_id).await;
            }
            self.publish_session_deleted(session_id, &tenant_id).await;
        }
        self.evict_slot_if_current(session_id, &slot).await;
        Ok(removed)
    }

    /// Cooperatively cancel any active or queued turn owned by `expected_tenant`,
    /// acquire the per-session live slot without deadlocking against inline
    /// `ApprovalBroker` waits, and atomically delete `session_id` only if it is
    /// still owned by `expected_tenant`.
    pub async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        let target = normalize_tenant_id(expected_tenant);
        let Some((slot, _turn_guard, _pending_delete)) = self
            .acquire_live_slot_for_delete(session_id, Some(&target))
            .await?
        else {
            return Ok(false);
        };
        let removed = self
            .persistence
            .delete_session_for_tenant(session_id, &target)
            .await?;
        if removed {
            if let Ok(Some(spill)) = self.spill_for_tenant(&target) {
                let _ = spill.delete_session_spills(session_id).await;
            }
            self.clear_session_runtime_state(session_id, &slot, None)
                .await;
            self.publish_session_deleted(session_id, &target).await;
            self.evict_slot_if_current(session_id, &slot).await;
        } else if self.persistence.read_header(session_id).await?.is_none() {
            let rest = slot.inbox.drain_all();
            self.ack_durable_inbox_items(&rest).await;
            slot.mark_deleted();
            if let Some(durable_inbox) = &self.durable_inbox {
                let _ = durable_inbox.delete_session(session_id).await;
            }
            self.evict_slot_if_current(session_id, &slot).await;
        }
        Ok(removed)
    }
}
