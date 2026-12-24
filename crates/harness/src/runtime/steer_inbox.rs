//! Crash-safe live steering, Dekker-ordered inbox flush, cross-tenant-safe
//! idle wakeup, and startup durable-inbox recovery on `HarnessRuntime`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use agistack_core::agent::projections::{enqueue_session_input, fold_session_inbox};
use agistack_core::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionEventPayload,
};
use agistack_core::ports::{CoreError, CoreResult};
use tokio::sync::watch;
use uuid::Uuid;

use crate::runtime::actor_registry::{InboxSyncState, PendingInboxItem, SessionSlot};
use crate::runtime::durable_inbox::DurableInboxEntry;
use crate::runtime::turn_executor::{FlushBroadcast, TurnInput};
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

impl HarnessRuntime {
    pub(crate) async fn ack_durable_inbox_keys(&self, keys: &[String]) {
        let Some(store) = &self.durable_inbox else {
            return;
        };
        for key in keys {
            if let Err(err) = store.delete(key).await {
                tracing::warn!(
                    key = %key,
                    error = %err,
                    "failed to delete acknowledged durable inbox entry"
                );
            }
        }
    }

    pub(crate) async fn ack_durable_inbox_items(&self, items: &[PendingInboxItem]) {
        if self.durable_inbox.is_none() {
            return;
        }
        let keys: Vec<String> = items.iter().filter_map(|i| i.durable_key.clone()).collect();
        self.ack_durable_inbox_keys(&keys).await;
    }

    pub async fn steer_message(&self, session_id: &str, text: &str) -> CoreResult<()> {
        self.steer_message_inner(session_id, None, text, None).await
    }

    pub async fn steer_message_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        text: &str,
    ) -> CoreResult<()> {
        self.steer_message_inner(session_id, Some(expected_tenant), text, None)
            .await
    }

    pub async fn steer_operation_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        text: &str,
        operation: super::InputFence<'_>,
    ) -> CoreResult<()> {
        self.steer_message_inner(session_id, Some(expected_tenant), text, Some(operation))
            .await
    }

    async fn steer_message_inner(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        text: &str,
        operation: Option<super::InputFence<'_>>,
    ) -> CoreResult<()> {
        let (resolved_tenant, session_created_at_ms) = if let Some(exp) = expected_tenant {
            let hdr = self.verify_session_tenant(session_id, exp).await?;
            (normalize_tenant_id(exp), Some(hdr.created_at_ms))
        } else {
            match self.persistence.read_header(session_id).await? {
                Some(hdr) => (normalize_tenant_id(&hdr.tenant_id), Some(hdr.created_at_ms)),
                None => {
                    let exists = self.actors.get_existing(session_id).await.is_some()
                        || !self.persistence.load_events(session_id).await?.is_empty();
                    if !exists {
                        return Err(CoreError::Storage(format!(
                            "session '{session_id}' was deleted"
                        )));
                    }
                    ("default".to_string(), None)
                }
            }
        };

        let slot = self.slot_for(session_id).await;
        if slot.is_deleted() {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        if slot.active_tenant_mismatch(&resolved_tenant) {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }

        if let Some(fence) = &operation {
            if session_created_at_ms != Some(fence.session_created_at_ms) || !(fence.authorized)() {
                return Err(CoreError::Storage("stale agent operation".into()));
            }
        }
        let state_rx = slot.inbox_state_tx.subscribe();
        let queued = QueuedInput {
            message_id: operation.map_or_else(
                || format!("steer-{}", Uuid::new_v4()),
                |f| f.message_id.to_owned(),
            ),
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            source: MessageSource::User,
        };

        let durable_key = if let Some(store) = &self.durable_inbox {
            let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            let entry = DurableInboxEntry::new(
                session_id,
                &resolved_tenant,
                expected_tenant.is_some(),
                session_created_at_ms,
                InboxTarget::NextStep,
                queued.clone(),
                now_ms,
            );
            store.put(&entry).await?;
            if slot.active_tenant_mismatch(&resolved_tenant) {
                let _ = store.delete(&entry.key).await;
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' tenant ownership changed"
                )));
            }
            if slot.is_deleted() || !self.actors.is_current_slot(session_id, &slot).await {
                let _ = store.delete(&entry.key).await;
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
            Some(entry.key)
        } else {
            None
        };

        let my_seq = slot.inbox.push_with_durable_key(
            InboxTarget::NextStep,
            queued,
            Some(resolved_tenant.clone()),
            durable_key.clone(),
        );
        std::sync::atomic::fence(Ordering::SeqCst);

        let had_next_step = match self
            .drain_or_wait_pushed_item(
                &slot,
                session_id,
                expected_tenant,
                &resolved_tenant,
                (InboxTarget::NextStep, my_seq),
                state_rx,
            )
            .await
        {
            Ok(ns) => ns,
            Err(err) => {
                if let Some(key) = durable_key {
                    self.ack_durable_inbox_keys(&[key]).await;
                }
                return Err(err);
            }
        };

        if had_next_step
            && !slot.is_deleted()
            && !slot.has_pending_delete_for_tenant(&resolved_tenant)
            && self
                .list_pending_approvals_durable(session_id)
                .await
                .is_empty()
        {
            self.schedule_idle_wakeup(&slot, session_id, expected_tenant.map(normalize_tenant_id));
        }
        Ok(())
    }

    /// Flush all pending items for `active_tenant` while the caller ALREADY holds `SlotLockGuard`.
    /// Returns `Ok(true)` if any flushed item targeted `InboxTarget::NextStep`.
    /// On any persistence error, requeues all unpersisted peer items (`Some(item.seq) != caller_seq`)
    /// back to the front of `slot.inbox` in original FIFO order so waiting peers retry cleanly.
    pub(crate) async fn flush_inbox_while_locked(
        &self,
        slot: &Arc<SessionSlot>,
        session_id: &str,
        expected_tenant: Option<&str>,
        active_tenant: &str,
        caller: Option<(InboxTarget, u64)>,
    ) -> CoreResult<bool> {
        if !self.actors.is_current_slot(session_id, slot).await {
            let rest = slot.inbox.drain_all();
            self.ack_durable_inbox_items(&rest).await;
            slot.mark_deleted();
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        if let Some(exp) = expected_tenant {
            if let Err(err) = self.verify_session_tenant(session_id, exp).await {
                let stale = slot.inbox.drain_all_for_tenant(Some(active_tenant));
                self.ack_durable_inbox_items(&stale).await;
                if matches!(self.persistence.read_header(session_id).await, Ok(None)) {
                    let rest = slot.inbox.drain_all();
                    self.ack_durable_inbox_items(&rest).await;
                    slot.mark_deleted();
                    self.evict_slot_if_current(session_id, slot).await;
                }
                return Err(err);
            }
        } else {
            let exists = self.persistence.read_header(session_id).await?.is_some()
                || !self.persistence.load_events(session_id).await?.is_empty();
            if !exists {
                let rest = slot.inbox.drain_all();
                self.ack_durable_inbox_items(&rest).await;
                slot.mark_deleted();
                self.evict_slot_if_current(session_id, slot).await;
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
        }

        let caller_seq = caller.map(|(_, seq)| seq);
        let mut had_next_step = false;
        let mut caller_flushed = caller.is_some_and(|(target, seq)| {
            slot.inbox
                .is_seq_committed_for_lane(active_tenant, target, seq)
        });
        while slot.inbox.has_items_for_tenant(Some(active_tenant)) {
            let items = slot.inbox.drain_all_for_tenant(Some(active_tenant));
            if items.is_empty() {
                break;
            }
            let batch_has_next_step = items.iter().any(|i| i.target == InboxTarget::NextStep);
            let batch_has_caller = caller_seq.is_some_and(|c| items.iter().any(|i| i.seq == c));
            let durable_keys: Vec<String> =
                items.iter().filter_map(|i| i.durable_key.clone()).collect();

            let persist_res: CoreResult<()> = async {
                let (lease_guard, fenced_p) = self
                    .acquire_turn_lease_and_persistence(session_id, expected_tenant)
                    .await?;
                let res = async {
                    let mut session = self.load_session(session_id).await?;
                    let prev_len = session.events().len();
                    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    for item in &items {
                        enqueue_session_input(
                            &mut session,
                            item.target,
                            item.input.clone(),
                            now_ms,
                        )?;
                    }
                    super::SupervisionPause::discard_stopped_operations(&mut session, now_ms)?;
                    self.flush_and_broadcast(
                        slot,
                        &session,
                        FlushBroadcast {
                            session_id,
                            already_persisted: prev_len,
                            already_broadcasted: prev_len,
                            expected_tenant,
                            broadcast_tenant: Some(active_tenant),
                            persistence: Some(fenced_p.as_ref()),
                        },
                    )
                    .await
                }
                .await;
                if let Some(guard) = lease_guard {
                    guard.release().await;
                }
                res
            }
            .await;

            if let Err(err) = persist_res {
                let peers: Vec<PendingInboxItem> = items
                    .into_iter()
                    .filter(|item| Some(item.seq) != caller_seq)
                    .collect();
                slot.inbox.requeue_front(peers);
                if caller_flushed {
                    break;
                }
                return Err(err);
            }

            if batch_has_next_step {
                had_next_step = true;
            }
            if batch_has_caller {
                caller_flushed = true;
            }
            self.ack_durable_inbox_keys(&durable_keys).await;
            slot.mark_batch_flushed(active_tenant, &items);
        }
        Ok(had_next_step)
    }

    /// Dekker-safe durability loop after pushing `my_seq` to `slot.inbox`:
    /// - If `turn_running == true`: verifies `active_tenant` matches (failing closed
    ///   and draining stale items if another tenant reclaimed the session) and breaks
    ///   immediately (`< 5ms`, zero LLM deadlock) while `DurableInboxPort` preserves
    ///   `SIGKILL` durability and the active turn's Dekker post-turn drain guarantees
    ///   live delivery.
    /// - If `turn_running == false`: races `try_lock_slot` against `state_rx.changed()`
    ///   until `is_seq_committed_for_lane(active_tenant, target, my_seq)` or a turn starts.
    pub(crate) async fn drain_or_wait_pushed_item(
        &self,
        slot: &Arc<SessionSlot>,
        session_id: &str,
        expected_tenant: Option<&str>,
        active_tenant: &str,
        pushed: (InboxTarget, u64),
        mut state_rx: watch::Receiver<InboxSyncState>,
    ) -> CoreResult<bool> {
        let (target, my_seq) = pushed;
        let norm_active_tenant = normalize_tenant_id(active_tenant);
        let mut had_next_step = false;
        loop {
            let st = *state_rx.borrow_and_update();
            if st.deleted {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
            if slot
                .inbox
                .is_seq_committed_for_lane(&norm_active_tenant, target, my_seq)
            {
                break;
            }
            if st.turn_running {
                match slot.active_tenant_snapshot().as_deref() {
                    Some(running) if running != norm_active_tenant.as_str() => {
                        let stale = slot.inbox.drain_all_for_tenant(Some(&norm_active_tenant));
                        self.ack_durable_inbox_items(&stale).await;
                        return Err(CoreError::Storage(format!(
                            "session '{session_id}' tenant ownership changed"
                        )));
                    }
                    Some(_) => {
                        if !slot.is_turn_running()
                            || slot.active_tenant_snapshot().as_deref()
                                != Some(norm_active_tenant.as_str())
                        {
                            continue;
                        }
                        break;
                    }
                    None => {
                        tokio::task::yield_now().await;
                        continue;
                    }
                }
            }
            if let Some(guard) = SessionSlot::try_lock_slot(slot) {
                if slot.is_deleted() {
                    drop(guard);
                    return Err(CoreError::Storage(format!(
                        "session '{session_id}' was deleted"
                    )));
                }
                if slot
                    .inbox
                    .is_seq_committed_for_lane(&norm_active_tenant, target, my_seq)
                {
                    drop(guard);
                    break;
                }
                let flushed = self
                    .flush_inbox_while_locked(
                        slot,
                        session_id,
                        expected_tenant,
                        &norm_active_tenant,
                        Some((target, my_seq)),
                    )
                    .await;
                drop(guard);
                match flushed {
                    Ok(ns) => had_next_step |= ns,
                    Err(err) => return Err(err),
                }
                if !slot.inbox.contains_seq(my_seq) {
                    break;
                }
                continue;
            }
            // Fast non-LLM lock holder (concurrent steer/receipt flush or ending turn final flush).
            if state_rx.changed().await.is_err() {
                break;
            }
        }
        Ok(had_next_step)
    }

    pub(crate) async fn post_unlock_drain_inbox(
        &self,
        slot: &Arc<SessionSlot>,
        session_id: &str,
        expected_tenant: Option<&str>,
        active_tenant: &str,
    ) -> bool {
        let mut had_next_step = false;
        while slot.inbox.has_items_for_tenant(Some(active_tenant)) {
            let Some(guard) = SessionSlot::try_lock_slot(slot) else {
                break;
            };
            let res = self
                .flush_inbox_while_locked(slot, session_id, expected_tenant, active_tenant, None)
                .await;
            drop(guard);
            match res {
                Ok(ns) => had_next_step |= ns,
                Err(_) => break,
            }
        }
        had_next_step
    }

    pub(crate) fn schedule_idle_wakeup(
        &self,
        slot: &Arc<SessionSlot>,
        session_id: &str,
        expected_tenant: Option<String>,
    ) {
        if slot.wakeup_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(rt) = self.self_weak.read().ok().and_then(|w| w.upgrade()) else {
            slot.wakeup_scheduled.store(false, Ordering::SeqCst);
            return;
        };
        let sid = session_id.to_string();
        let slot_bg = Arc::clone(slot);
        tokio::spawn(async move {
            rt.run_idle_wakeup_turn(&sid, expected_tenant.as_deref(), slot_bg)
                .await;
        });
    }

    pub(crate) async fn run_idle_wakeup_turn(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        scheduled_slot: Arc<SessionSlot>,
    ) {
        // Pre-check existence before acquiring live slot to avoid recreating zombie slots on deleted sessions.
        let exists_pre = if let Some(exp) = expected_tenant {
            self.verify_session_tenant(session_id, exp).await.is_ok()
        } else {
            self.persistence
                .read_header(session_id)
                .await
                .ok()
                .flatten()
                .is_some()
                || !self
                    .persistence
                    .load_events(session_id)
                    .await
                    .unwrap_or_default()
                    .is_empty()
        };
        if !exists_pre {
            scheduled_slot
                .wakeup_scheduled
                .store(false, Ordering::SeqCst);
            return;
        }

        if let Some(cur) = self.actors.get_existing(session_id).await {
            let pending = match expected_tenant {
                Some(exp) => cur.has_pending_delete_for_tenant(&normalize_tenant_id(exp)),
                None => cur.has_unscoped_pending_delete(),
            };
            if pending {
                scheduled_slot
                    .wakeup_scheduled
                    .store(false, Ordering::SeqCst);
                return;
            }
        }

        let Ok((live_slot, turn_guard)) = self.acquire_live_slot_for_turn(session_id).await else {
            scheduled_slot
                .wakeup_scheduled
                .store(false, Ordering::SeqCst);
            return;
        };
        scheduled_slot
            .wakeup_scheduled
            .store(false, Ordering::SeqCst);
        live_slot.wakeup_scheduled.store(false, Ordering::SeqCst);

        let pending_after_lock = match expected_tenant {
            Some(exp) => live_slot.has_pending_delete_for_tenant(&normalize_tenant_id(exp)),
            None => live_slot.has_unscoped_pending_delete(),
        };
        if live_slot.is_deleted() || pending_after_lock {
            return;
        }

        let resolved_tenant = if let Some(exp) = expected_tenant {
            match self.verify_session_tenant(session_id, exp).await {
                Ok(_) => normalize_tenant_id(exp),
                Err(_) => {
                    let norm_exp = normalize_tenant_id(exp);
                    let stale = live_slot.inbox.drain_all_for_tenant(Some(&norm_exp));
                    self.ack_durable_inbox_items(&stale).await;
                    if matches!(self.persistence.read_header(session_id).await, Ok(None)) {
                        let rest = live_slot.inbox.drain_all();
                        self.ack_durable_inbox_items(&rest).await;
                        live_slot.mark_deleted();
                        self.evict_slot_if_current(session_id, &live_slot).await;
                    }
                    return;
                }
            }
        } else {
            match self.persistence.read_header(session_id).await {
                Ok(Some(hdr)) => normalize_tenant_id(&hdr.tenant_id),
                Ok(None) => {
                    let has_ev = !self
                        .persistence
                        .load_events(session_id)
                        .await
                        .unwrap_or_default()
                        .is_empty();
                    if !has_ev {
                        let rest = live_slot.inbox.drain_all();
                        self.ack_durable_inbox_items(&rest).await;
                        live_slot.mark_deleted();
                        self.evict_slot_if_current(session_id, &live_slot).await;
                        return;
                    }
                    "default".to_string()
                }
                Err(_) => return,
            }
        };
        if live_slot.is_deleted() || live_slot.has_pending_delete_for_tenant(&resolved_tenant) {
            return;
        }

        let Ok(session) = self.load_session(session_id).await else {
            return;
        };
        if super::SupervisionPause::blocks_idle_wakeup(&session) {
            return;
        }
        let has_in_mem_next_step = live_slot
            .inbox
            .has_target_for_tenant(InboxTarget::NextStep, Some(&resolved_tenant));
        let has_persisted_next_step = fold_session_inbox(&session)
            .map(|s| !s.next_step.is_empty())
            .unwrap_or(false);
        if !has_in_mem_next_step && !has_persisted_next_step {
            return;
        }

        if let Err(err) = self
            .execute_turn_with_post_unlock_drain(
                TurnInput {
                    session_id,
                    expected_tenant,
                    prompt: "",
                    operation: None,
                    resume: None,
                    enqueue_user_prompt: false,
                    preset_id: None,
                    attachment_ids: &[],
                    depth: 0,
                    source: MessageSource::User,
                    allowed_tools_override: None,
                    system_prompt_override: None,
                    max_steps_override: None,
                },
                live_slot,
                turn_guard,
                None,
            )
            .await
        {
            tracing::warn!(
                session_id = %session_id,
                error = %err,
                "idle wakeup turn for queued steer exited with error"
            );
        }
    }

    /// Synchronously fold all unacknowledged durable inbox entries into their
    /// persisted `SessionLog`s (`InboxSpliced { target: NextStep }`) on host
    /// startup before serving HTTP/WS requests.
    ///
    /// Guarantees:
    /// - Exact FIFO ordering preserved per session.
    /// - Exactly-once idempotency across ALL historical `InboxSpliced` AND
    ///   claimed `UserMessage` events (zero duplicates on crash-between-commit-and-ack).
    /// - Fail-closed purging of deleted, tenant-reclaimed, or recreated sessions.
    /// - Works cleanly even when the crashed session ended mid-turn (`is_in_open_turn()`).
    pub async fn recover_durable_inbox(&self) -> CoreResult<usize> {
        let Some(store) = &self.durable_inbox else {
            return Ok(0);
        };
        let entries = store.list_all().await?;
        if entries.is_empty() {
            return Ok(0);
        }

        let mut grouped: BTreeMap<String, Vec<DurableInboxEntry>> = BTreeMap::new();
        for entry in entries {
            grouped
                .entry(entry.session_id.clone())
                .or_default()
                .push(entry);
        }

        let mut total_recovered = 0usize;
        for (session_id, group) in grouped {
            let (slot, _turn_guard) = self.acquire_live_slot(&session_id).await;
            let hdr_opt = self.persistence.read_header(&session_id).await?;

            let mut valid_entries = Vec::new();
            let mut stale_keys = Vec::new();
            let (active_tenant, tenant_scoped_write) = match hdr_opt {
                Some(hdr) => {
                    let hdr_tenant = normalize_tenant_id(&hdr.tenant_id);
                    for entry in group {
                        let tenant_ok = normalize_tenant_id(&entry.tenant_id) == hdr_tenant;
                        let creation_ok = entry
                            .session_created_at_ms
                            .is_none_or(|ts| ts == hdr.created_at_ms);
                        if tenant_ok && creation_ok {
                            valid_entries.push(entry);
                        } else {
                            stale_keys.push(entry.key);
                        }
                    }
                    let scoped = valid_entries.iter().any(|e| e.tenant_scoped);
                    (hdr_tenant, scoped)
                }
                None => {
                    if self.persistence.load_events(&session_id).await?.is_empty() {
                        stale_keys.extend(group.into_iter().map(|e| e.key));
                        self.ack_durable_inbox_keys(&stale_keys).await;
                        slot.mark_deleted();
                        self.evict_slot_if_current(&session_id, &slot).await;
                        continue;
                    }
                    for entry in group {
                        if !entry.tenant_scoped
                            && normalize_tenant_id(&entry.tenant_id) == "default"
                        {
                            valid_entries.push(entry);
                        } else {
                            stale_keys.push(entry.key);
                        }
                    }
                    ("default".to_string(), false)
                }
            };

            if !valid_entries.is_empty() {
                let mut session = self.load_session(&session_id).await?;
                let mut existing_ids: BTreeSet<String> = BTreeSet::new();
                for ev in session.iter_events() {
                    match &ev.payload {
                        SessionEventPayload::InboxSpliced { inserted, .. } => {
                            for q in inserted {
                                existing_ids.insert(q.message_id.clone());
                            }
                        }
                        SessionEventPayload::UserMessage { message_id, .. } => {
                            existing_ids.insert(message_id.clone());
                        }
                        _ => {}
                    }
                }

                let prev_len = session.events().len();
                let mut committed_keys = Vec::with_capacity(valid_entries.len());
                let mut recovered_count = 0usize;
                for entry in valid_entries {
                    committed_keys.push(entry.key);
                    if existing_ids.insert(entry.input.message_id.clone()) {
                        enqueue_session_input(
                            &mut session,
                            entry.target,
                            entry.input,
                            entry.created_at_ms,
                        )?;
                        recovered_count += 1;
                    }
                }

                if session.events().len() > prev_len {
                    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    super::SupervisionPause::discard_stopped_operations(&mut session, now)?;
                    let expected_tenant = tenant_scoped_write.then_some(active_tenant.as_str());
                    let (lease_guard, fenced_p) = self
                        .acquire_turn_lease_and_persistence(&session_id, expected_tenant)
                        .await?;
                    let flush_res = self
                        .flush_and_broadcast(
                            &slot,
                            &session,
                            FlushBroadcast {
                                session_id: &session_id,
                                already_persisted: prev_len,
                                already_broadcasted: prev_len,
                                expected_tenant,
                                broadcast_tenant: Some(&active_tenant),
                                persistence: Some(fenced_p.as_ref()),
                            },
                        )
                        .await;
                    if let Some(guard) = lease_guard {
                        guard.release().await;
                    }
                    flush_res?;
                }
                self.ack_durable_inbox_keys(&committed_keys).await;
                total_recovered += recovered_count;
            }

            if !stale_keys.is_empty() {
                self.ack_durable_inbox_keys(&stale_keys).await;
            }
        }

        Ok(total_recovered)
    }
}
