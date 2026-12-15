//! Bounded LRU + idle-TTL `SessionActorRegistry`, per-session `SessionSlot`,
//! lock-free monotonic `SessionInbox`, RAII `SlotLockGuard`, and `ActiveTurnGuard`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_core::agent::compaction_seam::AnchoredTokenMeter;
use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::projections::SessionProjectionRegistry;
use agistack_core::agent::session::{InboxTarget, QueuedInput};
use agistack_core::ports::{CoreError, CoreResult};
use tokio::sync::{watch, Mutex, OwnedMutexGuard};

use crate::session_ops::normalize_tenant_id;

pub const DEFAULT_MAX_CACHED_SLOTS: usize = 256;
pub const DEFAULT_SLOT_IDLE_TTL_SECS: u64 = 30 * 60;

/// Active turn subagent spawn policy enforced across both `CoordinationTools`
/// and EventBus `agistack.subagent-team` invocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActiveSpawnPolicy {
    pub can_spawn: bool,
    pub current_depth: u32,
    pub max_spawn_depth: u32,
}

/// Item queued into a session's in-memory inbox while a turn holds `slot.lock`.
#[derive(Debug, Clone)]
pub(crate) struct PendingInboxItem {
    pub seq: u64,
    pub target: InboxTarget,
    pub input: QueuedInput,
    pub expected_tenant: Option<String>,
    pub durable_key: Option<String>,
}

#[derive(Default, Clone, Copy)]
struct LaneWatermarks {
    next_turn: u64,
    next_step: u64,
}

#[derive(Default)]
struct InboxInner {
    next_seq: u64,
    queue: VecDeque<PendingInboxItem>,
    flushed_by_tenant: BTreeMap<String, LaneWatermarks>,
}

fn normalize_tenant_str(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default"
    } else {
        trimmed
    }
}

fn tenant_matches(item_tenant: &Option<String>, active_tenant: Option<&str>) -> bool {
    match (item_tenant.as_deref(), active_tenant) {
        (Some(exp), Some(act)) => normalize_tenant_str(exp) == normalize_tenant_str(act),
        (Some(exp), None) => normalize_tenant_str(exp) == "default",
        (None, _) => true,
    }
}

/// Lock-free (sync leaf mutex, never held across `.await`) per-session inbox
/// buffering live mid-turn steers (`NextStep`) and asynchronous subagent
/// settlement receipts (`NextTurn`) without contending on `slot.lock`.
#[derive(Default)]
pub(crate) struct SessionInbox {
    inner: StdMutex<InboxInner>,
    pub live: super::live_input::Mailbox,
}

impl SessionInbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(
        &self,
        target: InboxTarget,
        input: QueuedInput,
        expected_tenant: Option<String>,
    ) -> u64 {
        self.push_with_durable_key(target, input, expected_tenant, None)
    }

    pub fn push_with_durable_key(
        &self,
        target: InboxTarget,
        input: QueuedInput,
        expected_tenant: Option<String>,
        durable_key: Option<String>,
    ) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.next_seq = guard.next_seq.saturating_add(1);
        let seq = guard.next_seq;
        guard.queue.push_back(PendingInboxItem {
            seq,
            target,
            input,
            expected_tenant: expected_tenant.map(|t| normalize_tenant_id(&t)),
            durable_key,
        });
        seq
    }

    /// Drain all items belonging to `active_tenant`, retaining any items
    /// belonging to other tenants intact.
    pub fn drain_all_for_tenant(&self, active_tenant: Option<&str>) -> Vec<PendingInboxItem> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut keep = VecDeque::with_capacity(guard.queue.len());
        while let Some(item) = guard.queue.pop_front() {
            if tenant_matches(&item.expected_tenant, active_tenant) {
                out.push(item);
            } else {
                keep.push_back(item);
            }
        }
        guard.queue = keep;
        out
    }

    /// Drain items matching both `target` and `active_tenant`, retaining all
    /// non-matching items intact.
    pub fn drain_target_for_tenant(
        &self,
        target: InboxTarget,
        active_tenant: Option<&str>,
    ) -> Vec<PendingInboxItem> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut keep = VecDeque::with_capacity(guard.queue.len());
        while let Some(item) = guard.queue.pop_front() {
            if tenant_matches(&item.expected_tenant, active_tenant) && item.target == target {
                out.push(item);
            } else {
                keep.push_back(item);
            }
        }
        guard.queue = keep;
        out
    }

    pub fn has_items_for_tenant(&self, active_tenant: Option<&str>) -> bool {
        self.inner
            .lock()
            .map(|g| {
                g.queue
                    .iter()
                    .any(|item| tenant_matches(&item.expected_tenant, active_tenant))
            })
            .unwrap_or(false)
    }

    pub fn has_target_for_tenant(&self, target: InboxTarget, active_tenant: Option<&str>) -> bool {
        self.inner
            .lock()
            .map(|g| {
                g.queue.iter().any(|item| {
                    item.target == target && tenant_matches(&item.expected_tenant, active_tenant)
                })
            })
            .unwrap_or(false)
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.queue.is_empty())
            .unwrap_or(true)
    }

    pub fn contains_seq(&self, seq: u64) -> bool {
        self.inner
            .lock()
            .map(|g| g.queue.iter().any(|item| item.seq == seq))
            .unwrap_or(false)
    }

    /// Requeue unpersisted items at the front of the queue in their original FIFO order.
    pub fn requeue_front(&self, items: Vec<PendingInboxItem>) {
        if items.is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for item in items.into_iter().rev() {
            guard.queue.push_front(item);
        }
    }

    pub fn drain_all(&self) -> Vec<PendingInboxItem> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut guard.queue).into_iter().collect()
    }

    fn mark_lane_maxes(&self, tenant: &str, next_turn_max: u64, next_step_max: u64) -> bool {
        if next_turn_max == 0 && next_step_max == 0 {
            return false;
        }
        let norm = normalize_tenant_id(tenant);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.flushed_by_tenant.entry(norm).or_default();
        let mut advanced = false;
        if next_turn_max > entry.next_turn {
            entry.next_turn = next_turn_max;
            advanced = true;
        }
        if next_step_max > entry.next_step {
            entry.next_step = next_step_max;
            advanced = true;
        }
        advanced
    }

    /// Advance committed watermark for a single `(normalize_tenant_id(tenant), target)` lane.
    /// MUST be called strictly AFTER storage persistence succeeds (`Ok(())`).
    #[cfg(test)]
    pub fn mark_lane_flushed(&self, tenant: &str, target: InboxTarget, seq: u64) -> bool {
        match target {
            InboxTarget::NextTurn => self.mark_lane_maxes(tenant, seq, 0),
            InboxTarget::NextStep => self.mark_lane_maxes(tenant, 0, seq),
        }
    }

    /// Atomically advance per-lane committed watermarks from `(target, seq)` pairs.
    /// Returns `true` if any lane watermark strictly increased.
    pub fn mark_lanes_flushed(&self, tenant: &str, lanes: &[(InboxTarget, u64)]) -> bool {
        let mut next_turn_max = 0u64;
        let mut next_step_max = 0u64;
        for &(target, seq) in lanes {
            match target {
                InboxTarget::NextTurn => next_turn_max = next_turn_max.max(seq),
                InboxTarget::NextStep => next_step_max = next_step_max.max(seq),
            }
        }
        self.mark_lane_maxes(tenant, next_turn_max, next_step_max)
    }

    /// Atomically advance per-lane committed watermarks from committed `PendingInboxItem`s.
    /// Returns `true` if any lane watermark strictly increased.
    pub fn mark_batch_flushed(&self, tenant: &str, items: &[PendingInboxItem]) -> bool {
        let mut next_turn_max = 0u64;
        let mut next_step_max = 0u64;
        for item in items {
            match item.target {
                InboxTarget::NextTurn => next_turn_max = next_turn_max.max(item.seq),
                InboxTarget::NextStep => next_step_max = next_step_max.max(item.seq),
            }
        }
        self.mark_lane_maxes(tenant, next_turn_max, next_step_max)
    }

    /// Atomically verify under the single `InboxInner` mutex that `seq` has been
    /// durably committed for `(normalize_tenant_id(tenant), target)` AND is not
    /// currently queued.
    pub fn is_seq_committed_for_lane(&self, tenant: &str, target: InboxTarget, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        let norm = normalize_tenant_str(tenant);
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let committed = guard
            .flushed_by_tenant
            .get(norm)
            .is_some_and(|w| match target {
                InboxTarget::NextTurn => w.next_turn >= seq,
                InboxTarget::NextStep => w.next_step >= seq,
            });
        committed && !guard.queue.iter().any(|item| item.seq == seq)
    }
}

/// Watch-synchronized state coordinating Dekker-safe post-turn steer/receipt
/// durability and lock/delete wakeups without lost wakeups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InboxSyncState {
    pub flushed_gen: u64,
    pub turn_running: bool,
    pub deleted: bool,
    pub lock_released_gen: u64,
}

#[derive(Default)]
struct PendingDeleteState {
    unscoped: usize,
    by_tenant: BTreeMap<String, usize>,
}

/// Ref-counted, tenant-scoped RAII marker for an in-flight `delete_session`
/// (`tenant: None`) or `delete_session_for_tenant` (`tenant: Some(normalized)`).
/// Decrements its counter and bumps `lock_released_gen` on drop so no pending-delete
/// state or permit release wakeup can ever leak.
pub(crate) struct PendingDeleteGuard {
    slot: Arc<SessionSlot>,
    tenant: Option<String>,
}

impl Drop for PendingDeleteGuard {
    fn drop(&mut self) {
        {
            let mut state = self
                .slot
                .pending_deletes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match self.tenant.as_deref() {
                Some(t) => {
                    if let Some(count) = state.by_tenant.get_mut(t) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            state.by_tenant.remove(t);
                        }
                    }
                }
                None => {
                    state.unscoped = state.unscoped.saturating_sub(1);
                }
            }
        }
        self.slot.notify_lock_released();
    }
}

/// RAII guard for `SessionSlot::lock` that releases the mutex FIRST and then
/// bumps `InboxSyncState::lock_released_gen` so waiting idle steers or receipt
/// flushers wake with zero lost wakeups even on early `?` returns or panics.
pub(crate) struct SlotLockGuard {
    guard: Option<OwnedMutexGuard<()>>,
    slot: Arc<SessionSlot>,
}

impl SlotLockGuard {
    pub(crate) fn from_owned(slot: Arc<SessionSlot>, guard: OwnedMutexGuard<()>) -> Self {
        Self {
            guard: Some(guard),
            slot,
        }
    }
}

impl Drop for SlotLockGuard {
    fn drop(&mut self) {
        let _ = self.guard.take();
        self.slot.notify_lock_released();
    }
}

/// Per-session actor state.
pub(crate) struct SessionSlot {
    pub lock: Arc<Mutex<()>>,
    pub active_turn: AtomicBool,
    pub active_turn_number: AtomicU32,
    pub active_tenant_scoped: AtomicBool,
    pub wakeup_scheduled: AtomicBool,
    pub cancel: Arc<StdMutex<Option<LoopCancellation>>>,
    pub active_tenant: Arc<StdMutex<Option<String>>>,
    pub active_spawn_policy: Arc<StdMutex<Option<ActiveSpawnPolicy>>>,
    pending_deletes: StdMutex<PendingDeleteState>,
    pub inbox: Arc<SessionInbox>,
    pub inbox_state_tx: watch::Sender<InboxSyncState>,
    pub token_meter: Arc<AnchoredTokenMeter>,
    pub projections: Arc<Mutex<SessionProjectionRegistry>>,
    last_touched_ms: AtomicI64,
}

impl SessionSlot {
    pub fn new() -> Self {
        let (inbox_state_tx, _) = watch::channel(InboxSyncState::default());
        Self {
            lock: Arc::new(Mutex::new(())),
            active_turn: AtomicBool::new(false),
            active_turn_number: AtomicU32::new(0),
            active_tenant_scoped: AtomicBool::new(false),
            wakeup_scheduled: AtomicBool::new(false),
            cancel: Arc::new(StdMutex::new(None)),
            active_tenant: Arc::new(StdMutex::new(None)),
            active_spawn_policy: Arc::new(StdMutex::new(None)),
            pending_deletes: StdMutex::new(PendingDeleteState::default()),
            inbox: Arc::new(SessionInbox::new()),
            inbox_state_tx,
            token_meter: Arc::new(AnchoredTokenMeter::new()),
            projections: Arc::new(Mutex::new(SessionProjectionRegistry::new())),
            last_touched_ms: AtomicI64::new(chrono::Utc::now().timestamp_millis()),
        }
    }

    pub fn try_lock_slot(slot: &Arc<Self>) -> Option<SlotLockGuard> {
        Arc::clone(&slot.lock)
            .try_lock_owned()
            .ok()
            .map(|guard| SlotLockGuard::from_owned(Arc::clone(slot), guard))
    }

    pub fn notify_lock_released(&self) {
        self.inbox_state_tx.send_modify(|s| {
            s.lock_released_gen = s.lock_released_gen.wrapping_add(1);
        });
    }

    pub fn set_turn_running(&self, running: bool) {
        self.inbox_state_tx.send_modify(|s| {
            s.turn_running = running;
        });
    }

    pub fn notify_inbox_flushed(&self) {
        self.inbox_state_tx.send_modify(|s| {
            s.flushed_gen = s.flushed_gen.wrapping_add(1);
        });
    }

    pub fn mark_lanes_flushed(&self, tenant: &str, lanes: &[(InboxTarget, u64)]) {
        if self.inbox.mark_lanes_flushed(tenant, lanes) {
            self.notify_inbox_flushed();
        }
    }

    pub fn mark_batch_flushed(&self, tenant: &str, items: &[PendingInboxItem]) {
        if self.inbox.mark_batch_flushed(tenant, items) {
            self.notify_inbox_flushed();
        }
    }

    pub fn mark_deleted(&self) {
        self.inbox_state_tx.send_modify(|s| {
            s.deleted = true;
        });
    }

    pub fn subscribe_inbox_state(&self) -> watch::Receiver<InboxSyncState> {
        self.inbox_state_tx.subscribe()
    }

    pub fn is_deleted(&self) -> bool {
        self.inbox_state_tx.borrow().deleted
    }

    pub fn is_turn_running(&self) -> bool {
        self.inbox_state_tx.borrow().turn_running
    }

    pub fn active_cancel_snapshot(&self) -> Option<LoopCancellation> {
        self.cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Atomically snapshot `(active_tenant, cancel)` under canonical lock order
    /// (`cancel` -> `active_tenant`), releasing both sync locks immediately.
    pub fn active_turn_cancel_snapshot(&self) -> (Option<String>, Option<LoopCancellation>) {
        let cg = self.cancel.lock().unwrap_or_else(|e| e.into_inner());
        let active = self.active_tenant.lock().unwrap_or_else(|e| e.into_inner());
        (active.clone(), cg.clone())
    }

    pub fn active_tenant_snapshot(&self) -> Option<String> {
        self.active_tenant
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn active_tenant_mismatch(&self, expected_tenant: &str) -> bool {
        let norm = normalize_tenant_str(expected_tenant);
        self.active_tenant
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            .is_some_and(|active| active != norm)
    }

    pub fn begin_pending_delete(slot: &Arc<Self>, tenant: Option<&str>) -> PendingDeleteGuard {
        let norm = tenant.map(normalize_tenant_id);
        {
            let mut state = slot
                .pending_deletes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match norm.as_deref() {
                Some(t) => *state.by_tenant.entry(t.to_string()).or_insert(0) += 1,
                None => state.unscoped = state.unscoped.saturating_add(1),
            }
        }
        slot.notify_lock_released();
        PendingDeleteGuard {
            slot: Arc::clone(slot),
            tenant: norm,
        }
    }

    pub fn has_pending_delete_for_tenant(&self, tenant: &str) -> bool {
        let norm = normalize_tenant_str(tenant);
        let state = self
            .pending_deletes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.unscoped > 0 || state.by_tenant.get(norm).copied().unwrap_or(0) > 0
    }

    pub fn has_unscoped_pending_delete(&self) -> bool {
        self.pending_deletes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unscoped
            > 0
    }

    pub fn has_any_pending_delete(&self) -> bool {
        let state = self
            .pending_deletes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.unscoped > 0 || !state.by_tenant.is_empty()
    }

    pub fn touch(&self) {
        self.last_touched_ms
            .store(chrono::Utc::now().timestamp_millis(), Ordering::Relaxed);
    }

    pub fn last_touched_ms(&self) -> i64 {
        self.last_touched_ms.load(Ordering::Relaxed)
    }

    pub fn is_idle_evictable(slot: &Arc<Self>) -> bool {
        if Arc::strong_count(slot) > 1 {
            return false;
        }
        if slot.active_turn.load(Ordering::SeqCst) {
            return false;
        }
        if slot.wakeup_scheduled.load(Ordering::SeqCst) {
            return false;
        }
        if slot.has_any_pending_delete() {
            return false;
        }
        if slot.lock.try_lock().is_err() {
            return false;
        }
        if !slot.inbox.is_empty() {
            return false;
        }
        true
    }
}

/// RAII guard tracking `active_turn`, `cancel`, `active_tenant`, and
/// `active_spawn_policy` on a `SessionSlot` so panics or dropped futures
/// never leave a slot permanently busy or misattributed.
pub(crate) struct ActiveTurnGuard {
    slot: Arc<SessionSlot>,
    finished: bool,
}

impl ActiveTurnGuard {
    pub async fn enter(
        slot: Arc<SessionSlot>,
        cancel: LoopCancellation,
        tenant: String,
        tenant_scoped: bool,
    ) -> Self {
        slot.touch();
        let norm_tenant = normalize_tenant_id(&tenant);
        {
            // Canonical lock order: cancel -> active_tenant (zero .await inside).
            // Both fields become visible atomically BEFORE `set_turn_running(true)`.
            let mut cg = slot.cancel.lock().unwrap_or_else(|e| e.into_inner());
            let mut active = slot.active_tenant.lock().unwrap_or_else(|e| e.into_inner());
            slot.active_turn_number.store(0, Ordering::SeqCst);
            *cg = Some(cancel);
            *active = Some(norm_tenant);
        }
        slot.active_tenant_scoped
            .store(tenant_scoped, Ordering::SeqCst);
        slot.active_turn.store(true, Ordering::SeqCst);
        slot.set_turn_running(true);
        Self {
            slot,
            finished: false,
        }
    }

    fn clear_state(&self) {
        self.slot.set_turn_running(false);
        self.slot.inbox.live.close();
        self.slot.active_turn.store(false, Ordering::SeqCst);
        self.slot
            .active_tenant_scoped
            .store(false, Ordering::SeqCst);
        {
            let mut cg = self.slot.cancel.lock().unwrap_or_else(|e| e.into_inner());
            let mut active = self
                .slot
                .active_tenant
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.slot.active_turn_number.store(0, Ordering::SeqCst);
            *cg = None;
            *active = None;
        }
        if let Ok(mut policy) = self.slot.active_spawn_policy.lock() {
            *policy = None;
        }
        self.slot.touch();
    }

    pub async fn finish(mut self) {
        self.clear_state();
        self.finished = true;
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.clear_state();
        }
    }
}

/// Bounded LRU + idle-TTL registry of per-session actors.
pub(crate) struct SessionActorRegistry {
    slots: Mutex<BTreeMap<String, Arc<SessionSlot>>>,
    max_slots: usize,
    idle_ttl: Duration,
}

impl SessionActorRegistry {
    pub fn new(max_slots: usize, idle_ttl: Duration) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            max_slots: max_slots.max(1),
            idle_ttl,
        }
    }

    pub async fn get_existing(&self, session_id: &str) -> Option<Arc<SessionSlot>> {
        let guard = self.slots.lock().await;
        guard.get(session_id).map(|slot| {
            slot.touch();
            Arc::clone(slot)
        })
    }

    pub async fn is_current_slot(&self, session_id: &str, slot: &Arc<SessionSlot>) -> bool {
        self.slots
            .lock()
            .await
            .get(session_id)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
    }

    pub async fn slot_for(&self, session_id: &str) -> Arc<SessionSlot> {
        let mut guard = self.slots.lock().await;
        if let Some(existing) = guard.get(session_id) {
            existing.touch();
            return Arc::clone(existing);
        }
        if guard.len() >= self.max_slots {
            Self::evict_locked(&mut guard, self.max_slots.saturating_sub(1), self.idle_ttl);
        }
        let created = Arc::new(SessionSlot::new());
        guard.insert(session_id.to_string(), Arc::clone(&created));
        created
    }

    /// Acquire the lock for the currently live [`SessionSlot`] of `session_id`,
    /// retrying if a concurrent delete or eviction removed the slot while waiting.
    pub async fn acquire_live_slot(&self, session_id: &str) -> (Arc<SessionSlot>, SlotLockGuard) {
        loop {
            let slot = self.slot_for(session_id).await;
            let guard = Arc::clone(&slot.lock).lock_owned().await;
            let still_current = self
                .slots
                .lock()
                .await
                .get(session_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &slot));
            if still_current {
                slot.touch();
                let lock_guard = SlotLockGuard::from_owned(Arc::clone(&slot), guard);
                return (slot, lock_guard);
            }
            drop(guard);
            slot.notify_lock_released();
        }
    }

    /// Acquire the lock for the currently live [`SessionSlot`] of `session_id` for a
    /// turn or idle wakeup. Retries on non-deletion LRU/TTL eviction, but fails fast
    /// with `Err("session '...' was deleted")` if the slot we waited on was deleted
    /// while we were parked — preventing post-delete zombie slots and unscoped session
    /// resurrection.
    pub async fn acquire_live_slot_for_turn(
        &self,
        session_id: &str,
    ) -> CoreResult<(Arc<SessionSlot>, SlotLockGuard)> {
        loop {
            let slot = self.slot_for(session_id).await;
            let guard = Arc::clone(&slot.lock).lock_owned().await;
            let still_current = self
                .slots
                .lock()
                .await
                .get(session_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &slot));
            if still_current {
                slot.touch();
                let lock_guard = SlotLockGuard::from_owned(Arc::clone(&slot), guard);
                return Ok((slot, lock_guard));
            }
            let was_deleted = slot.is_deleted();
            drop(guard);
            slot.notify_lock_released();
            if was_deleted {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
        }
    }

    pub async fn evict_slot_if_current(&self, session_id: &str, slot: &Arc<SessionSlot>) {
        let mut guard = self.slots.lock().await;
        if guard
            .get(session_id)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
        {
            guard.remove(session_id);
        }
    }

    /// Actively evict TTL-expired and LRU idle slots exceeding `max_slots`.
    /// Returns the number of evicted slots.
    pub async fn evict_idle_slots(&self) -> usize {
        let mut guard = self.slots.lock().await;
        Self::evict_locked(&mut guard, self.max_slots, self.idle_ttl)
    }

    pub async fn cached_slot_count(&self) -> usize {
        self.slots.lock().await.len()
    }

    pub async fn active_session_ids(&self) -> Vec<String> {
        self.slots.lock().await.keys().cloned().collect()
    }

    fn evict_locked(
        map: &mut BTreeMap<String, Arc<SessionSlot>>,
        target_cap: usize,
        idle_ttl: Duration,
    ) -> usize {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let ttl_ms = idle_ttl.as_millis().min(i64::MAX as u128) as i64;
        let mut evicted = 0usize;

        // 1. Reclaim TTL-expired idle slots first.
        let expired: Vec<String> = map
            .iter()
            .filter(|(_, slot)| {
                SessionSlot::is_idle_evictable(slot)
                    && now_ms.saturating_sub(slot.last_touched_ms()) >= ttl_ms
            })
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in expired {
            if map.remove(&sid).is_some() {
                evicted += 1;
            }
        }

        // 2. If still above capacity, evict oldest idle slots by LRU timestamp.
        if map.len() > target_cap {
            let mut candidates: Vec<(i64, String)> = map
                .iter()
                .filter(|(_, slot)| SessionSlot::is_idle_evictable(slot))
                .map(|(sid, slot)| (slot.last_touched_ms(), sid.clone()))
                .collect();
            candidates.sort_by_key(|(ts, _)| *ts);
            let need = map.len().saturating_sub(target_cap);
            for (_, sid) in candidates.into_iter().take(need) {
                if map.remove(&sid).is_some() {
                    evicted += 1;
                }
            }
        }
        evicted
    }
}
