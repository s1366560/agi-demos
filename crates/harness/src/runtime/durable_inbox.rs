//! Crash-safe write-ahead pending inbox port (`DurableInboxPort`), bijective
//! FIFO namespace key encoding, in-memory test store, and sequence-thresholded
//! acknowledgment tracker (`PendingDurableAcks`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use agistack_core::agent::compaction_seam::SyncedSessionJournal;
use agistack_core::agent::session::{InboxTarget, QueuedInput};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::runtime::actor_registry::{PendingInboxItem, SessionInbox};
use crate::session_ops::normalize_tenant_id;

/// Indexed hyphenated namespace prefix used in SQLite `runtime_settings`
/// (`ORDER BY namespace ASC`, zero SQL `LIKE` `_` wildcard characters).
pub const DURABLE_INBOX_KEY_PREFIX: &str = "inbox-wal:";

static NEXT_DURABLE_INBOX_ORDER: AtomicU64 = AtomicU64::new(1);

/// Hex-encode `session_id` so prefixes are 100% bijective and immune to `:`, `%`, `_`, `\`,
/// and prefix collisions (e.g. `"s1"` vs `"s10"`).
pub fn encode_session_key_segment(session_id: &str) -> String {
    let mut out = String::with_capacity(session_id.len() * 2);
    for b in session_id.as_bytes() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Namespace prefix covering strictly `session_id`'s pending durable inbox entries.
pub fn session_durable_inbox_prefix(session_id: &str) -> String {
    format!(
        "{DURABLE_INBOX_KEY_PREFIX}{}:",
        encode_session_key_segment(session_id)
    )
}

/// Canonical lexicographically-ordered key preserving FIFO order across same-ms bursts.
pub fn build_durable_inbox_key(
    session_id: &str,
    created_at_ms: u64,
    order_seq: u64,
    message_id: &str,
) -> String {
    format!(
        "{}{created_at_ms:020}:{order_seq:020}:{message_id}",
        session_durable_inbox_prefix(session_id)
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableInboxEntry {
    pub key: String,
    pub session_id: String,
    pub tenant_id: String,
    pub tenant_scoped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_created_at_ms: Option<u64>,
    pub target: InboxTarget,
    pub input: QueuedInput,
    pub created_at_ms: u64,
    pub order_seq: u64,
}

impl DurableInboxEntry {
    pub fn new(
        session_id: &str,
        tenant_id: &str,
        tenant_scoped: bool,
        session_created_at_ms: Option<u64>,
        target: InboxTarget,
        input: QueuedInput,
        created_at_ms: u64,
    ) -> Self {
        let order_seq = NEXT_DURABLE_INBOX_ORDER.fetch_add(1, Ordering::SeqCst);
        let key = build_durable_inbox_key(session_id, created_at_ms, order_seq, &input.message_id);
        Self {
            key,
            session_id: session_id.to_string(),
            tenant_id: normalize_tenant_id(tenant_id),
            tenant_scoped,
            session_created_at_ms,
            target,
            input,
            created_at_ms,
            order_seq,
        }
    }
}

/// Write-ahead side-queue decoupled from `segment_events.seq` so mid-turn and
/// concurrent idle steers achieve crash-safe durability (`SIGKILL` + restart)
/// without contending on `SessionSlot::lock`.
#[async_trait]
pub trait DurableInboxPort: Send + Sync {
    async fn put(&self, entry: &DurableInboxEntry) -> CoreResult<()>;
    async fn delete(&self, key: &str) -> CoreResult<bool>;
    async fn delete_session(&self, session_id: &str) -> CoreResult<()>;
    /// Return all pending entries ordered lexicographically by `entry.key` (strict FIFO per session).
    async fn list_all(&self) -> CoreResult<Vec<DurableInboxEntry>>;
}

/// Thread-safe in-memory [`DurableInboxPort`] for unit and crash-recovery tests.
#[derive(Debug, Default)]
pub struct InMemoryDurableInbox {
    entries: StdMutex<BTreeMap<String, DurableInboxEntry>>,
}

impl InMemoryDurableInbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl DurableInboxPort for InMemoryDurableInbox {
    async fn put(&self, entry: &DurableInboxEntry) -> CoreResult<()> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| CoreError::Storage("durable inbox lock poisoned".into()))?;
        guard.insert(entry.key.clone(), entry.clone());
        Ok(())
    }

    async fn delete(&self, key: &str) -> CoreResult<bool> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| CoreError::Storage("durable inbox lock poisoned".into()))?;
        Ok(guard.remove(key).is_some())
    }

    async fn delete_session(&self, session_id: &str) -> CoreResult<()> {
        let prefix = session_durable_inbox_prefix(session_id);
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| CoreError::Storage("durable inbox lock poisoned".into()))?;
        guard.retain(|k, _| !k.starts_with(&prefix));
        Ok(())
    }

    async fn list_all(&self) -> CoreResult<Vec<DurableInboxEntry>> {
        let guard = self
            .entries
            .lock()
            .map_err(|_| CoreError::Storage("durable inbox lock poisoned".into()))?;
        Ok(guard.values().cloned().collect())
    }
}

/// Tracks `(event_len_threshold, durable_key)` pairs spliced into an in-flight
/// `SessionLog` so keys are NEVER deleted from `DurableInboxPort` until
/// `append_events` has actually committed at least `event_len_threshold` events.
#[derive(Default)]
pub(crate) struct PendingDurableAcks {
    pending: StdMutex<Vec<(usize, String)>>,
}

impl PendingDurableAcks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, event_len_threshold: usize, key: String) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.push((event_len_threshold, key));
    }

    pub fn take_ready(&self, persisted_len: usize) -> Vec<String> {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        let mut remaining = Vec::with_capacity(guard.len());
        for (threshold, key) in guard.drain(..) {
            if threshold <= persisted_len {
                ready.push(key);
            } else {
                remaining.push((threshold, key));
            }
        }
        *guard = remaining;
        ready
    }
}

/// Tracks `(event_len_threshold, target, seq)` tuples spliced into an in-flight
/// `SessionLog` so per-lane commit watermarks NEVER advance until storage
/// persistence (`SyncedSessionJournal::flush_pending` or `flush_and_broadcast`)
/// commits at least `event_len_threshold` events.
#[derive(Default)]
pub(crate) struct PendingLaneMarks {
    pending: StdMutex<Vec<(usize, InboxTarget, u64)>>,
}

impl PendingLaneMarks {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, event_len_threshold: usize, target: InboxTarget, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.push((event_len_threshold, target, seq));
    }

    pub fn take_ready(&self, persisted_len: usize) -> Vec<(InboxTarget, u64)> {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        let mut remaining = Vec::with_capacity(guard.len());
        for (threshold, target, seq) in guard.drain(..) {
            if threshold <= persisted_len {
                ready.push((target, seq));
            } else {
                remaining.push((threshold, target, seq));
            }
        }
        *guard = remaining;
        ready
    }
}

/// Tracks `(event_len_threshold, PendingInboxItem)` pairs drained from
/// `SessionInbox` into an in-flight `SessionLog` (pre-turn or mid-turn) so
/// any unpersisted items are requeued back to the front of `SessionInbox` in
/// exact FIFO order if the turn exits before storage commits them.
#[derive(Default)]
pub(crate) struct PendingRequeueItems {
    pending: StdMutex<Vec<(usize, PendingInboxItem)>>,
}

impl PendingRequeueItems {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, event_len_threshold: usize, item: PendingInboxItem) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.push((event_len_threshold, item));
    }

    pub fn discard_ready(&self, persisted_len: usize) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(threshold, _)| *threshold > persisted_len);
    }

    pub fn take_all(&self) -> Vec<PendingInboxItem> {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain(..).map(|(_, item)| item).collect()
    }
}

/// RAII drop guard ensuring any pre-turn or mid-turn drained `PendingInboxItem`s
/// that were not yet durably persisted to storage are requeued at the front of
/// `SessionInbox` in original FIFO order on early `?` returns, errors, or panics.
pub(crate) struct TurnInboxRequeueGuard {
    inbox: Arc<SessionInbox>,
    pending: Arc<PendingRequeueItems>,
    journal: Option<SyncedSessionJournal>,
    disarmed: bool,
}

impl TurnInboxRequeueGuard {
    pub fn new(inbox: Arc<SessionInbox>, pending: Arc<PendingRequeueItems>) -> Self {
        Self {
            inbox,
            pending,
            journal: None,
            disarmed: false,
        }
    }

    pub fn attach_journal(&mut self, journal: SyncedSessionJournal) {
        self.journal = Some(journal);
    }

    pub fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for TurnInboxRequeueGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            if let Some(ref journal) = self.journal {
                self.pending.discard_ready(journal.persisted_len());
            }
            let unpersisted = self.pending.take_all();
            if !unpersisted.is_empty() {
                self.inbox.requeue_front(unpersisted);
            }
        }
    }
}
