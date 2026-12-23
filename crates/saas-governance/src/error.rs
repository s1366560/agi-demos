//! Structured error types for SaaS governance, quotas, double-confirm, and persistence.

use agistack_admin_contracts::QuotaDimension;
use thiserror::Error;

/// Canonical governance error surface shared by `apps/admin-api` and `apps/host`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum GovernanceError {
    #[error("validation error: {0}")]
    Validation(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("quota exceeded for tenant '{tenant_id}' on '{dimension:?}': current={current}, requested={requested}, limit={limit}")]
    QuotaExceeded {
        tenant_id: String,
        dimension: QuotaDimension,
        current: u64,
        requested: u64,
        limit: u64,
    },

    #[error("double confirmation failed: {0}")]
    ConfirmationInvalid(String),

    #[error("storage error: {0}")]
    Storage(String),
}

pub type GovernanceResult<T> = Result<T, GovernanceError>;

/// Current UTC wall time in milliseconds since UNIX epoch.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
