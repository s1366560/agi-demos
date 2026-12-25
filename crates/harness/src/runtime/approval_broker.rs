//! Inline async `ApprovalBroker` (`ApprovalPort`), thread-safe `ApprovalLedger`
//! with per-call `oneshot` waiters, and lock-free `ApprovalProjectionNotifier`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::tool_pipeline::{ApprovalPort, PreToolDecision, ToolExecutionView};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::runtime::actor_registry::SessionActorRegistry;
use crate::session_ops::normalize_tenant_id;

/// A pending human-in-the-loop approval or question awaiting user resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub call_id: String,
    pub session_id: String,
    pub tool_name: String,
    /// `"tool_approval"` or `"ask_user"`.
    pub kind: String,
    pub reason: String,
    pub raw_arguments: String,
    pub options: Vec<String>,
    pub created_at_ms: i64,
}

/// Human resolution for a pending approval or `ask_user` prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    ApproveOnce,
    ApproveSession,
    Deny { reason: String },
    Answer { text: String },
}

pub(crate) fn decision_matches_kind(is_ask_user: bool, decision: &ApprovalDecision) -> bool {
    matches!(decision, ApprovalDecision::Answer { .. }) == is_ask_user
}

pub(super) struct WaiterEntry {
    tenant_id: String,
    tool_name: String,
    tx: oneshot::Sender<ApprovalDecision>,
}

#[derive(Default)]
pub(super) struct LedgerState {
    inline_broker_attached: bool,
    pub(super) pending: BTreeMap<(String, String), PendingApproval>,
    /// Inline approval metadata staged by `PreExecutePolicy` while an attached
    /// `ApprovalBroker` finishes async tenant verification before atomically
    /// promoting into `pending` + `waiters`. Hidden from `list_pending()`.
    staged_pending: BTreeMap<(String, String), PendingApproval>,
    session_grants: BTreeMap<String, BTreeSet<String>>,
    /// Approved one-shot fingerprints `(session_id, canonical_fingerprint)` consumed on next call.
    once_fingerprints: BTreeMap<(String, String), usize>,
    /// Live inline suspended approval waiters keyed by `(session_id, call_id)`.
    pub(super) waiters: BTreeMap<(String, String), WaiterEntry>,
}

/// Thread-safe HITL approval ledger shared between `PermissionPresetPolicy`,
/// `ApprovalBroker`, `HarnessRuntime`, and HTTP/WS/ACP resolution endpoints.
#[derive(Clone)]
pub struct ApprovalLedger {
    pub(super) inner: Arc<RwLock<LedgerState>>,
    waiter_version_tx: Arc<watch::Sender<u64>>,
}

impl Default for ApprovalLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalLedger {
    pub fn new() -> Self {
        let (waiter_version_tx, _) = watch::channel(0u64);
        Self {
            inner: Arc::new(RwLock::new(LedgerState::default())),
            waiter_version_tx: Arc::new(waiter_version_tx),
        }
    }

    pub(super) fn notify_waiter_change(&self) {
        self.waiter_version_tx
            .send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn subscribe_waiter_events(&self) -> watch::Receiver<u64> {
        self.waiter_version_tx.subscribe()
    }

    /// Mark that an inline [`ApprovalBroker`] is attached to this ledger so
    /// [`Self::stage_pending`] holds metadata in `staged_pending` until the
    /// broker atomically promotes it alongside its live `oneshot` waiter.
    pub fn mark_inline_broker_attached(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.inline_broker_attached = true;
        }
    }

    /// Stage an inline `PreExecutePolicy` approval prompt.
    /// Hidden from `list_pending()` when an [`ApprovalBroker`] is attached until
    /// [`Self::activate_staged_and_register_waiter`] promotes it atomically;
    /// directly recorded in `pending` when no inline broker is attached.
    pub fn stage_pending(&self, item: PendingApproval) {
        if let Ok(mut guard) = self.inner.write() {
            let key = (item.session_id.clone(), item.call_id.clone());
            if guard.inline_broker_attached {
                guard.staged_pending.insert(key, item);
            } else {
                guard.pending.insert(key, item);
            }
        }
    }

    /// Record an externally visible pending approval directly into `pending`
    /// (used by non-broker workflow approval gates and post-restart/seeded entries).
    pub fn record_pending(&self, item: PendingApproval) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .pending
                .insert((item.session_id.clone(), item.call_id.clone()), item);
        }
    }

    pub fn remove_staged(&self, session_id: &str, call_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .staged_pending
                .remove(&(session_id.to_string(), call_id.to_string()));
        }
        self.notify_waiter_change();
    }

    pub fn has_staged_pending(&self, session_id: &str, call_id: &str) -> bool {
        self.inner
            .read()
            .map(|g| {
                g.staged_pending
                    .contains_key(&(session_id.to_string(), call_id.to_string()))
            })
            .unwrap_or(false)
    }

    pub fn has_pending(&self, session_id: &str, call_id: &str) -> bool {
        self.inner
            .read()
            .map(|g| {
                g.pending
                    .contains_key(&(session_id.to_string(), call_id.to_string()))
            })
            .unwrap_or(false)
    }

    /// Snapshot `(has_waiter, has_staged_pending, has_pending)` under a single read lock.
    pub fn call_presence(&self, session_id: &str, call_id: &str) -> (bool, bool, bool) {
        self.inner
            .read()
            .map(|g| {
                let key = (session_id.to_string(), call_id.to_string());
                (
                    g.waiters.contains_key(&key),
                    g.staged_pending.contains_key(&key),
                    g.pending.contains_key(&key),
                )
            })
            .unwrap_or((false, false, false))
    }

    pub fn list_pending(&self, session_id: &str) -> Vec<PendingApproval> {
        self.inner
            .read()
            .map(|g| {
                g.pending
                    .iter()
                    .filter(|((sid, _), _)| sid == session_id)
                    .map(|(_, v)| v.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn take_pending(&self, session_id: &str, call_id: &str) -> Option<PendingApproval> {
        self.inner.write().ok().and_then(|mut g| {
            g.pending
                .remove(&(session_id.to_string(), call_id.to_string()))
        })
    }

    /// A continuation cannot supersede even a staged approval. Inability
    /// to read the ledger leaves the existing operation suspended.
    pub(super) fn allows_resume(&self, session_id: &str) -> bool {
        self.inner.read().is_ok_and(|g| {
            !g.pending
                .keys()
                .chain(g.staged_pending.keys())
                .chain(g.waiters.keys())
                .any(|(sid, _)| sid == session_id)
        })
    }

    pub fn clear_pending(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|(sid, _), _| sid != session_id);
            guard.staged_pending.retain(|(sid, _), _| sid != session_id);
        }
        self.notify_waiter_change();
    }

    /// Clear all pending approvals, staged entries, inline waiters, session-level grants,
    /// and one-shot approved fingerprints for `session_id` (used on session delete
    /// so a reclaimed `session_id` never inherits prior grants).
    pub fn clear_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.pending.retain(|(sid, _), _| sid != session_id);
            guard.staged_pending.retain(|(sid, _), _| sid != session_id);
            guard.waiters.retain(|(sid, _), _| sid != session_id);
            guard.session_grants.remove(session_id);
            guard
                .once_fingerprints
                .retain(|(sid, _), _| sid != session_id);
        }
        self.notify_waiter_change();
    }

    pub fn grant_session_tool(&self, session_id: &str, tool_name: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .session_grants
                .entry(session_id.to_string())
                .or_default()
                .insert(tool_name.to_string());
        }
    }

    pub fn grant_once_fingerprint(&self, session_id: &str, tool_name: &str, raw_arguments: &str) {
        let fp = canonical_fingerprint(tool_name, raw_arguments);
        if let Ok(mut guard) = self.inner.write() {
            *guard
                .once_fingerprints
                .entry((session_id.to_string(), fp))
                .or_insert(0) += 1;
        }
    }

    pub fn is_granted_and_consume(&self, session_id: &str, tool_name: &str, args: &Value) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        if guard
            .session_grants
            .get(session_id)
            .is_some_and(|set| set.contains(tool_name))
        {
            return true;
        }
        let fp = canonical_fingerprint_value(tool_name, args);
        let key = (session_id.to_string(), fp);
        if let Some(count) = guard.once_fingerprints.get_mut(&key) {
            if *count > 0 {
                *count -= 1;
                if *count == 0 {
                    guard.once_fingerprints.remove(&key);
                }
                return true;
            }
        }
        false
    }

    pub fn register_waiter(
        &self,
        session_id: &str,
        call_id: &str,
        tenant_id: &str,
        tool_name: &str,
    ) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.inner.write() {
            guard.waiters.insert(
                (session_id.to_string(), call_id.to_string()),
                WaiterEntry {
                    tenant_id: normalize_tenant_id(tenant_id),
                    tool_name: tool_name.to_string(),
                    tx,
                },
            );
        }
        self.notify_waiter_change();
        rx
    }

    /// Atomically promote any staged `PendingApproval` for `(session_id, call_id)`
    /// into `pending` AND register its live `oneshot` waiter under a single write lock.
    pub fn activate_staged_and_register_waiter(
        &self,
        session_id: &str,
        call_id: &str,
        tenant_id: &str,
        tool_name: &str,
    ) -> oneshot::Receiver<ApprovalDecision> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.inner.write() {
            let key = (session_id.to_string(), call_id.to_string());
            if let Some(staged) = guard.staged_pending.remove(&key) {
                guard.pending.insert(key.clone(), staged);
            }
            guard.waiters.insert(
                key,
                WaiterEntry {
                    tenant_id: normalize_tenant_id(tenant_id),
                    tool_name: tool_name.to_string(),
                    tx,
                },
            );
        }
        self.notify_waiter_change();
        rx
    }

    pub fn remove_waiter(&self, session_id: &str, call_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            let key = (session_id.to_string(), call_id.to_string());
            guard.waiters.remove(&key);
            guard.pending.remove(&key);
            guard.staged_pending.remove(&key);
        }
        self.notify_waiter_change();
    }

    pub fn has_waiter(&self, session_id: &str, call_id: &str) -> bool {
        self.inner
            .read()
            .map(|g| {
                g.waiters
                    .contains_key(&(session_id.to_string(), call_id.to_string()))
            })
            .unwrap_or(false)
    }

    /// Resolve a live inline approval waiter WITHOUT touching `SessionSlot::lock`.
    /// Returns `Ok(true)` if an inline waiter was resolved, `Ok(false)` if no live
    /// waiter exists (caller falls back to post-restart continuation turn), or
    /// `Err` if `expected_tenant` does not match the suspended waiter's tenant.
    pub fn resolve_waiter(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> CoreResult<bool> {
        self.resolve_waiter_at(session_id, expected_tenant, call_id, decision, None)
    }

    /// Compare and consume the exact approval shown to the caller under one lock.
    pub fn resolve_waiter_at(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        call_id: &str,
        decision: ApprovalDecision,
        expected_ms: Option<i64>,
    ) -> CoreResult<bool> {
        let delivered = {
            let mut guard = self
                .inner
                .write()
                .map_err(|_| CoreError::Tool("approval ledger lock poisoned".into()))?;
            let key = (session_id.to_string(), call_id.to_string());
            if expected_ms.is_some_and(|ms| {
                guard
                    .pending
                    .get(&key)
                    .is_none_or(|p| p.created_at_ms != ms)
            }) {
                return Ok(false);
            }
            if let Some(existing) = guard.waiters.get(&key) {
                if let Some(exp) = expected_tenant {
                    let target = normalize_tenant_id(exp);
                    if existing.tenant_id != target {
                        return Err(CoreError::Storage(format!(
                            "session '{session_id}' tenant ownership changed"
                        )));
                    }
                }
                let is_ask_user = guard.pending.get(&key).map_or_else(
                    || existing.tool_name == "ask_user",
                    |p| p.kind == "ask_user",
                );
                if !decision_matches_kind(is_ask_user, &decision) {
                    return Ok(false);
                }
            } else {
                return Ok(false);
            }

            let Some(waiter) = guard.waiters.remove(&key) else {
                return Ok(false);
            };
            guard.pending.remove(&key);
            guard.staged_pending.remove(&key);
            let grant_session = matches!(decision, ApprovalDecision::ApproveSession);
            let delivered = waiter.tx.send(decision).is_ok();
            if grant_session && delivered {
                guard
                    .session_grants
                    .entry(session_id.to_string())
                    .or_default()
                    .insert(waiter.tool_name);
            }
            delivered
        };
        self.notify_waiter_change();
        Ok(delivered)
    }

    /// Cancel and drop all live waiters, pending items, and staged entries for `session_id`
    /// so every suspended `ApprovalBroker` immediately wakes and returns `Cancel`.
    pub fn cancel_session_waiters(&self, session_id: &str) -> usize {
        let count = {
            let Ok(mut guard) = self.inner.write() else {
                return 0;
            };
            let keys: Vec<(String, String)> = guard
                .waiters
                .keys()
                .filter(|(sid, _)| sid == session_id)
                .cloned()
                .collect();
            let count = keys.len();
            for key in keys {
                guard.waiters.remove(&key);
                guard.pending.remove(&key);
            }
            guard.pending.retain(|(sid, _), _| sid != session_id);
            guard.staged_pending.retain(|(sid, _), _| sid != session_id);
            count
        };
        self.notify_waiter_change();
        count
    }

    /// Cancel and drop only live waiters (and their associated pending/staged entries)
    /// belonging to `expected_tenant` on `session_id`, leaving any other tenant's
    /// waiters intact even under concurrent delete/reclaim preemption.
    pub fn cancel_session_waiters_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> usize {
        let target = normalize_tenant_id(expected_tenant);
        let count = {
            let Ok(mut guard) = self.inner.write() else {
                return 0;
            };
            let keys: Vec<(String, String)> = guard
                .waiters
                .iter()
                .filter(|((sid, _), entry)| sid == session_id && entry.tenant_id == target)
                .map(|(k, _)| k.clone())
                .collect();
            let count = keys.len();
            for key in keys {
                guard.waiters.remove(&key);
                guard.pending.remove(&key);
                guard.staged_pending.remove(&key);
            }
            count
        };
        if count > 0 {
            self.notify_waiter_change();
        }
        count
    }

    /// Remove an inline waiter when parking a long-running approval while retaining
    /// its durable `pending` record so a later `resolve_approval` resumes cleanly.
    pub fn release_waiter_keep_pending(&self, session_id: &str, call_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard
                .waiters
                .remove(&(session_id.to_string(), call_id.to_string()));
        }
        self.notify_waiter_change();
    }

    /// Prune expired non-waiter pending approvals older than `ttl_ms`.
    pub fn prune_expired_pending(&self, now_ms: i64, ttl_ms: i64) -> usize {
        if ttl_ms <= 0 {
            return 0;
        }
        let removed = {
            let Ok(mut guard) = self.inner.write() else {
                return 0;
            };
            let expired: Vec<(String, String)> = guard
                .pending
                .iter()
                .filter(|(key, item)| {
                    !guard.waiters.contains_key(*key)
                        && item.created_at_ms > 0
                        && now_ms.saturating_sub(item.created_at_ms) >= ttl_ms
                })
                .map(|(k, _)| k.clone())
                .collect();
            let count = expired.len();
            for key in expired {
                guard.pending.remove(&key);
            }
            count
        };
        if removed > 0 {
            self.notify_waiter_change();
        }
        removed
    }
}

/// Callback invoked by [`ApprovalBroker`] right before suspending and after resolving
/// so the host can broadcast a `Projection` containing `pending_hitl_calls` without
/// acquiring `SessionSlot::lock`.
#[async_trait]
pub trait ApprovalProjectionNotifier: Send + Sync {
    async fn notify_approval_pending(&self, session_id: &str, tenant_id: &str);
    async fn notify_approval_resolved(&self, session_id: &str, tenant_id: &str);
}

struct PendingApprovalCleanupGuard {
    ledger: ApprovalLedger,
    session_id: String,
    call_id: String,
    armed: bool,
}

impl PendingApprovalCleanupGuard {
    fn new(ledger: ApprovalLedger, session_id: &str, call_id: &str) -> Self {
        Self {
            ledger,
            session_id: session_id.to_string(),
            call_id: call_id.to_string(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingApprovalCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            self.ledger.remove_waiter(&self.session_id, &self.call_id);
        }
    }
}

/// Inline async [`ApprovalPort`] suspending inside the active `ToolExecutionPipeline`
/// step until a human decision arrives via [`ApprovalLedger::resolve_waiter`] or
/// the turn's [`agistack_core::LoopCancellation`] fires.
pub struct ApprovalBroker {
    ledger: ApprovalLedger,
    persistence: Arc<dyn SessionPersistencePort>,
    notifier: Option<Arc<dyn ApprovalProjectionNotifier>>,
    actors: Option<Arc<SessionActorRegistry>>,
    inline_park_timeout: Option<std::time::Duration>,
}

impl ApprovalBroker {
    pub fn new(
        ledger: ApprovalLedger,
        persistence: Arc<dyn SessionPersistencePort>,
        notifier: Option<Arc<dyn ApprovalProjectionNotifier>>,
    ) -> Self {
        ledger.mark_inline_broker_attached();
        Self {
            ledger,
            persistence,
            notifier,
            actors: None,
            inline_park_timeout: None,
        }
    }

    pub(crate) fn with_actors(mut self, actors: Arc<SessionActorRegistry>) -> Self {
        self.actors = Some(actors);
        self
    }

    pub fn with_inline_park_timeout(mut self, timeout: Option<std::time::Duration>) -> Self {
        self.inline_park_timeout = timeout.filter(|d| !d.is_zero());
        self
    }

    async fn resolve_tenant(&self, session_id: &str) -> Result<String, String> {
        match self.persistence.read_header(session_id).await {
            Ok(Some(header)) => {
                let persisted = normalize_tenant_id(&header.tenant_id);
                if let Some(actors) = &self.actors {
                    if let Some(slot) = actors.get_existing(session_id).await {
                        if slot.active_turn.load(std::sync::atomic::Ordering::SeqCst) {
                            let pinned = slot.active_tenant.lock().ok().and_then(|g| g.clone());
                            if let Some(active) = pinned {
                                if active != persisted {
                                    return Err(format!(
                                        "session '{session_id}' tenant ownership changed during active turn"
                                    ));
                                }
                            }
                        }
                    }
                }
                Ok(persisted)
            }
            Err(err) => Err(format!("failed to read session header: {err}")),
            Ok(None) => {
                if let Some(actors) = &self.actors {
                    if let Some(slot) = actors.get_existing(session_id).await {
                        let active = slot.active_turn.load(std::sync::atomic::Ordering::SeqCst);
                        let scoped = slot
                            .active_tenant_scoped
                            .load(std::sync::atomic::Ordering::SeqCst);
                        if active && !scoped {
                            if let Some(t) = slot.active_tenant.lock().ok().and_then(|g| g.clone())
                            {
                                return Ok(t);
                            }
                        }
                    }
                }
                Err(format!(
                    "session '{session_id}' header missing or deleted; refusing fail-open approval"
                ))
            }
        }
    }
}

#[async_trait]
impl ApprovalPort for ApprovalBroker {
    async fn request_approval(&self, exec: &ToolExecutionView, _reason: &str) -> PreToolDecision {
        let mut cleanup_guard =
            PendingApprovalCleanupGuard::new(self.ledger.clone(), &exec.session_id, &exec.call_id);
        let token = CancellationToken::new();
        let _cancel_guard = exec.cancel.as_ref().map(|c| {
            let t = token.clone();
            c.on_cancel_guard(move || t.cancel())
        });
        if token.is_cancelled() {
            self.ledger.remove_staged(&exec.session_id, &exec.call_id);
            self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
            cleanup_guard.disarm();
            return PreToolDecision::Cancel;
        }

        let tenant_res = tokio::select! {
            biased;
            _ = token.cancelled() => {
                self.ledger.remove_staged(&exec.session_id, &exec.call_id);
                self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
                cleanup_guard.disarm();
                return PreToolDecision::Cancel;
            }
            res = self.resolve_tenant(&exec.session_id) => res,
        };

        let tenant_id = match tenant_res {
            Ok(t) => t,
            Err(reason) => {
                tracing::error!(
                    session_id = %exec.session_id,
                    call_id = %exec.call_id,
                    error = %reason,
                    "approval broker tenant resolution failed; failing closed"
                );
                self.ledger.remove_staged(&exec.session_id, &exec.call_id);
                self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
                cleanup_guard.disarm();
                return PreToolDecision::Cancel;
            }
        };

        if token.is_cancelled() {
            self.ledger.remove_staged(&exec.session_id, &exec.call_id);
            self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
            cleanup_guard.disarm();
            return PreToolDecision::Cancel;
        }

        let rx = self.ledger.activate_staged_and_register_waiter(
            &exec.session_id,
            &exec.call_id,
            &tenant_id,
            &exec.name,
        );

        if let Some(notifier) = &self.notifier {
            notifier
                .notify_approval_pending(&exec.session_id, &tenant_id)
                .await;
        }

        let park_sleep = async {
            match self.inline_park_timeout {
                Some(dur) => tokio::time::sleep(dur).await,
                None => std::future::pending::<()>().await,
            }
        };

        let mut parked = false;
        let decision = tokio::select! {
            biased;
            _ = token.cancelled() => {
                self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
                cleanup_guard.disarm();
                PreToolDecision::Cancel
            }
            res = rx => match res {
                Ok(ApprovalDecision::ApproveOnce) => {
                    cleanup_guard.disarm();
                    PreToolDecision::Allow
                }
                Ok(ApprovalDecision::ApproveSession) => {
                    cleanup_guard.disarm();
                    PreToolDecision::Allow
                }
                Ok(ApprovalDecision::Deny { reason }) => {
                    cleanup_guard.disarm();
                    PreToolDecision::Deny {
                        code: "APPROVAL_DENIED".into(),
                        reason,
                    }
                }
                Ok(ApprovalDecision::Answer { text }) => {
                    cleanup_guard.disarm();
                    PreToolDecision::Respond {
                        output_json: json!({ "answer": text }).to_string(),
                    }
                }
                Err(_) => {
                    self.ledger.remove_waiter(&exec.session_id, &exec.call_id);
                    cleanup_guard.disarm();
                    PreToolDecision::Cancel
                }
            },
            _ = park_sleep => {
                // Release the inline waiter and session turn lock while keeping the
                // pending approval durable so a later resolve_approval resumes cleanly.
                self.ledger
                    .release_waiter_keep_pending(&exec.session_id, &exec.call_id);
                cleanup_guard.disarm();
                parked = true;
                PreToolDecision::Deny {
                    code: "AWAITING_HUMAN".into(),
                    reason: format!(
                        "Approval for '{}' parked while awaiting human response; resolve to continue.",
                        exec.name
                    ),
                }
            }
        };

        if !parked {
            if let Some(notifier) = &self.notifier {
                notifier
                    .notify_approval_resolved(&exec.session_id, &tenant_id)
                    .await;
            }
        }

        decision
    }
}

pub fn canonical_fingerprint(name: &str, raw_arguments: &str) -> String {
    let val = serde_json::from_str::<Value>(raw_arguments).unwrap_or(Value::Null);
    canonical_fingerprint_value(name, &val)
}

pub fn canonical_fingerprint_value(name: &str, args: &Value) -> String {
    let norm = serde_jcs::to_string(args).unwrap_or_else(|_| args.to_string());
    format!("{name}:{norm}")
}

#[cfg(test)]
#[path = "approval_broker_tests.rs"]
mod receipt_tests;
