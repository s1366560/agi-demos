//! Wasm32-clean distributed session writer lease fencing contracts.
//!
//! Backends that support multi-writer deployments (such as PostgreSQL) implement
//! [`SessionLeasePort`] so concurrent turns across multiple host instances cannot
//! interleave events or bypass epoch fencing. Single-node local backends (SQLite,
//! in-memory) do not need to supply a lease port.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::session::SessionEventEnvelope;
use crate::ports::CoreResult;

/// Fenced writer lease token granted for a single session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLeaseToken {
    pub session_id: String,
    pub owner: String,
    pub epoch: i64,
    pub expires_at_ms: i64,
}

/// Optional distributed session lease port for multi-instance Cloud deployments.
///
/// Time is injected (`now_ms`, `ttl_ms`) so this trait remains strictly
/// `wasm32-unknown-unknown` portable with zero `std::time` or `tokio` deps.
#[async_trait]
pub trait SessionLeasePort: Send + Sync {
    /// Acquire a new writer lease for `session_id` (advancing `lease_epoch` monotonically).
    /// Returns `Ok(None)` when another live writer currently holds the lease.
    async fn acquire_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<SessionLeaseToken>>;

    /// Renew an already-held lease at its exact `epoch` without advancing `lease_epoch`.
    /// Returns `Ok(None)` if the lease was stolen, released, or expired.
    async fn renew_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        epoch: i64,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<SessionLeaseToken>>;

    /// Release a lease iff both `owner` and `epoch` still match.
    async fn release_session_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        owner: &str,
        epoch: i64,
    ) -> CoreResult<bool>;

    /// Append events fenced by an active [`SessionLeaseToken`].
    /// Implementations must atomically verify `(owner, epoch, expires_at_ms >= now_ms)`
    /// inside the same write transaction that checks contiguous sequence numbers.
    async fn append_events_with_lease(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        lease: &SessionLeaseToken,
        now_ms: i64,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()>;
}
