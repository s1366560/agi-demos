//! Bounded, single-use, short-TTL WebSocket authentication ticket store.
//!
//! Mints 256-bit OS CSPRNG URL-safe base64 tickets bound to the caller's exact
//! [`PrincipalContext`] (preserving `auth_method`, `tenant_id`, `role`, and
//! `permissions` verbatim) with a 30-second TTL and bounded FIFO capacity.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agistack_runtime::PrincipalContext;

/// Default lifetime of a minted one-time WebSocket ticket.
pub const WS_TICKET_TTL_SECS: u64 = 30;
pub const WS_TICKET_TTL: Duration = Duration::from_secs(WS_TICKET_TTL_SECS);
/// Maximum number of concurrently active unconsumed tickets retained in memory.
pub const WS_TICKET_MAX_ENTRIES: usize = 4096;
const WS_TICKET_ENTROPY_BYTES: usize = 32;

struct WsTicketEntry {
    principal: PrincipalContext,
    expires_at: Instant,
}

struct WsTicketStoreInner {
    entries: HashMap<String, WsTicketEntry>,
    order: VecDeque<String>,
}

/// Optional distributed persistence backend for multi-replica Cloud deployments
/// (e.g. PostgreSQL `ws_tickets` with atomic `DELETE ... RETURNING`).
pub trait WsTicketBackend: Send + Sync {
    fn store_ticket(
        &self,
        ticket_hash: &str,
        principal: &PrincipalContext,
        expires_at_ms: i64,
    ) -> Result<(), String>;

    fn consume_ticket(&self, ticket_hash: &str, now_ms: i64) -> Option<PrincipalContext>;
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Thread-safe bounded store of single-use WebSocket upgrade tickets.
#[derive(Clone)]
pub struct WsTicketStore {
    inner: Arc<Mutex<WsTicketStoreInner>>,
    backend: Option<Arc<dyn WsTicketBackend>>,
    ttl: Duration,
    max_entries: usize,
}

impl Default for WsTicketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl WsTicketStore {
    pub fn new() -> Self {
        Self::with_limits(WS_TICKET_TTL, WS_TICKET_MAX_ENTRIES)
    }

    pub fn with_limits(ttl: Duration, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(WsTicketStoreInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
            })),
            backend: None,
            ttl,
            max_entries: max_entries.max(1),
        }
    }

    /// Attach a shared multi-replica backend (such as PostgreSQL) so tickets
    /// minted on replica A can be atomically consumed strictly once on replica B.
    pub fn with_backend(mut self, backend: Arc<dyn WsTicketBackend>) -> Self {
        self.backend = Some(backend);
        self
    }

    pub fn ttl_secs(&self) -> u64 {
        self.ttl.as_secs()
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Mint a fresh 256-bit CSPRNG one-time ticket bound verbatim to `principal`.
    pub fn issue(&self, principal: PrincipalContext) -> Result<(String, u64), String> {
        if let Some(backend) = &self.backend {
            let ticket =
                agistack_vault_auth::secrets::try_generate_urlsafe_token(WS_TICKET_ENTROPY_BYTES)
                    .map_err(|e| format!("failed to generate websocket ticket entropy: {e}"))?;
            let ticket_hash = agistack_vault_auth::sha256_hex(ticket.as_bytes());
            let expires_at_ms = now_epoch_ms()
                .saturating_add(i64::try_from(self.ttl.as_millis()).unwrap_or(30_000));
            backend.store_ticket(&ticket_hash, &principal, expires_at_ms)?;
            return Ok((ticket, self.ttl.as_secs()));
        }
        self.issue_at(principal, Instant::now())
    }

    fn issue_at(&self, principal: PrincipalContext, now: Instant) -> Result<(String, u64), String> {
        let ticket =
            agistack_vault_auth::secrets::try_generate_urlsafe_token(WS_TICKET_ENTROPY_BYTES)
                .map_err(|e| format!("failed to generate websocket ticket entropy: {e}"))?;

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Evict expired and already-consumed entries from the FIFO head.
        while let Some(front) = inner.order.front() {
            match inner.entries.get(front) {
                None => {
                    inner.order.pop_front();
                }
                Some(entry) if now > entry.expires_at => {
                    if let Some(expired_key) = inner.order.pop_front() {
                        inner.entries.remove(&expired_key);
                    }
                }
                Some(_) => break,
            }
        }

        // 2. Defensive full expired sweep if still at capacity.
        if inner.entries.len() >= self.max_entries {
            inner.entries.retain(|_, entry| now <= entry.expires_at);
        }

        // 3. FIFO eviction of oldest live entries if saturated.
        while inner.entries.len() >= self.max_entries {
            let Some(oldest) = inner.order.pop_front() else {
                inner.entries.clear();
                break;
            };
            inner.entries.remove(&oldest);
        }

        // 4. Compact `order` queue to prevent unbounded drift after out-of-order consumes.
        if inner.order.len() > self.max_entries.saturating_mul(2) {
            let WsTicketStoreInner { entries, order } = &mut *inner;
            order.retain(|k| entries.contains_key(k));
        }

        inner.entries.insert(
            ticket.clone(),
            WsTicketEntry {
                principal,
                expires_at: now + self.ttl,
            },
        );
        inner.order.push_back(ticket.clone());
        Ok((ticket, self.ttl.as_secs()))
    }

    /// Atomically consume a one-time ticket, returning its bound [`PrincipalContext`]
    /// if and only if the ticket existed and has not expired.
    pub fn consume(&self, ticket: &str) -> Option<PrincipalContext> {
        if ticket.is_empty() {
            return None;
        }
        if let Some(backend) = &self.backend {
            let ticket_hash = agistack_vault_auth::sha256_hex(ticket.as_bytes());
            return backend.consume_ticket(&ticket_hash, now_epoch_ms());
        }
        self.consume_at(ticket, Instant::now())
    }

    fn consume_at(&self, ticket: &str, now: Instant) -> Option<PrincipalContext> {
        if ticket.is_empty() {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entries.remove(ticket)?;
        if now <= entry.expires_at {
            Some(entry.principal)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn sample_principal(user: &str, tenant: &str, role: &str, method: &str) -> PrincipalContext {
        PrincipalContext {
            tenant_id: tenant.into(),
            user_id: user.into(),
            email: format!("{user}@test.local"),
            role: role.into(),
            permissions: BTreeSet::from(["agistack.agent-runtime:read".to_string()]),
            auth_method: method.into(),
        }
    }

    #[test]
    fn issue_and_consume_preserves_principal_verbatim_and_blocks_replay() {
        let store = WsTicketStore::new();
        let desktop = PrincipalContext::local_desktop();
        let (ticket, ttl) = store.issue(desktop.clone()).unwrap();
        assert_eq!(ttl, WS_TICKET_TTL_SECS);
        assert_eq!(
            ticket.len(),
            43,
            "32 bytes URL-safe base64 no-pad is 43 chars"
        );
        assert!(ticket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));

        let consumed = store.consume(&ticket).unwrap();
        assert_eq!(consumed.auth_method, "local_ipc");
        assert!(consumed.is_platform_superadmin());
        assert_eq!(consumed.tenant_id, desktop.tenant_id);
        assert_eq!(consumed.user_id, desktop.user_id);

        // Single-use replay MUST return None.
        assert!(store.consume(&ticket).is_none());
        assert!(store.consume("").is_none());
        assert!(store.is_empty());
    }

    #[test]
    fn concurrent_multi_thread_consume_allows_strictly_one_winner() {
        let store = WsTicketStore::new();
        let principal = sample_principal("u1", "acme", "member", "jwt");
        let (ticket, _) = store.issue(principal).unwrap();

        let winners = std::thread::scope(|s| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let st = store.clone();
                    let tk = ticket.clone();
                    s.spawn(move || st.consume(&tk).is_some())
                })
                .collect();
            handles
                .into_iter()
                .map(|h| usize::from(h.join().unwrap()))
                .sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert!(store.is_empty());
    }

    #[test]
    fn exact_ttl_boundary_enforces_expiry_and_evicts_entry() {
        let ttl = Duration::from_secs(30);
        let store = WsTicketStore::with_limits(ttl, 16);
        let t0 = Instant::now();

        let (tk_ok, _) = store
            .issue_at(sample_principal("u1", "acme", "viewer", "jwt"), t0)
            .unwrap();
        assert!(store.consume_at(&tk_ok, t0 + ttl).is_some());

        let (tk_exp, _) = store
            .issue_at(sample_principal("u2", "acme", "viewer", "jwt"), t0)
            .unwrap();
        assert!(store
            .consume_at(&tk_exp, t0 + ttl + Duration::from_nanos(1))
            .is_none());
        assert!(store.is_empty());
    }

    #[test]
    fn capacity_evicts_expired_first_then_oldest_fifo_and_compacts_order_drift() {
        let ttl = Duration::from_secs(30);
        let store = WsTicketStore::with_limits(ttl, 4);
        let t0 = Instant::now();

        // Fill capacity: 1 old (expires early) + 3 newer.
        let (t_old, _) = store
            .issue_at(sample_principal("old", "t", "viewer", "jwt"), t0)
            .unwrap();
        let t1 = t0 + Duration::from_secs(10);
        let (t_a, _) = store
            .issue_at(sample_principal("a", "t", "viewer", "jwt"), t1)
            .unwrap();
        let (t_b, _) = store
            .issue_at(sample_principal("b", "t", "viewer", "jwt"), t1)
            .unwrap();
        let (t_c, _) = store
            .issue_at(sample_principal("c", "t", "viewer", "jwt"), t1)
            .unwrap();
        assert_eq!(store.len(), 4);

        // At t0 + 31s, t_old is expired while t_a/b/c are still alive -> t_old is evicted first.
        let t2 = t0 + Duration::from_secs(31);
        let (t_d, _) = store
            .issue_at(sample_principal("d", "t", "viewer", "jwt"), t2)
            .unwrap();
        assert_eq!(store.len(), 4);
        assert!(store.consume_at(&t_old, t2).is_none());

        // Refill to 4 live entries and insert a 5th -> oldest live (t_a) is FIFO-evicted.
        let (t_e, _) = store
            .issue_at(sample_principal("e", "t", "viewer", "jwt"), t2)
            .unwrap();
        assert_eq!(store.len(), 4);
        assert!(store.consume_at(&t_a, t2).is_none());
        assert!(store.consume_at(&t_b, t2).is_some());
        assert!(store.consume_at(&t_c, t2).is_some());
        assert!(store.consume_at(&t_d, t2).is_some());
        assert!(store.consume_at(&t_e, t2).is_some());
        assert!(store.is_empty());

        // Drift compaction test: 500 issue+consume cycles keep `order.len() <= max_entries * 2`.
        let small = WsTicketStore::with_limits(ttl, 8);
        for i in 0..500 {
            let (tk, _) = small
                .issue(sample_principal(&format!("u{i}"), "t", "viewer", "jwt"))
                .unwrap();
            assert!(small.consume(&tk).is_some());
        }
        let order_len = small.inner.lock().unwrap().order.len();
        assert!(
            order_len <= 16,
            "order queue must stay bounded after repeated consumes, got {order_len}"
        );
    }

    #[test]
    fn shared_backend_enables_cross_replica_single_use_tickets() {
        struct MemSharedBackend(Mutex<HashMap<String, (PrincipalContext, i64)>>);
        impl WsTicketBackend for MemSharedBackend {
            fn store_ticket(
                &self,
                ticket_hash: &str,
                principal: &PrincipalContext,
                expires_at_ms: i64,
            ) -> Result<(), String> {
                self.0
                    .lock()
                    .unwrap()
                    .insert(ticket_hash.to_string(), (principal.clone(), expires_at_ms));
                Ok(())
            }
            fn consume_ticket(&self, ticket_hash: &str, now_ms: i64) -> Option<PrincipalContext> {
                let (p, exp) = self.0.lock().unwrap().remove(ticket_hash)?;
                (now_ms <= exp).then_some(p)
            }
        }

        let shared = Arc::new(MemSharedBackend(Mutex::new(HashMap::new())));
        let replica_a = WsTicketStore::new().with_backend(shared.clone());
        let replica_b = WsTicketStore::new().with_backend(shared);

        let principal = sample_principal("u-multi", "acme", "member", "jwt");
        let (ticket, ttl) = replica_a.issue(principal.clone()).unwrap();
        assert_eq!(ttl, WS_TICKET_TTL_SECS);
        assert_eq!(ticket.len(), 43);

        // Consumed on replica B succeeds exactly once.
        let got = replica_b.consume(&ticket).unwrap();
        assert_eq!(got.user_id, "u-multi");
        assert_eq!(got.tenant_id, "acme");
        // Replay on either replica fails closed.
        assert!(replica_a.consume(&ticket).is_none());
        assert!(replica_b.consume(&ticket).is_none());
    }
}
