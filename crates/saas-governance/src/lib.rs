//! Shared SaaS governance, authoritative quota engine, platform RBAC/session revocation,
//! double-confirmation challenges, durable audit trail, and external resource attribution ledger.

pub mod audit;
pub mod auth_store;
pub mod confirm;
pub mod error;
pub mod external_resources;
pub mod mem_auth;
mod mem_auth_users;
#[cfg(test)]
mod p3_parity_tests;
pub mod pg_audit;
pub mod pg_auth;
mod pg_auth_users;
pub mod pg_external;
pub mod pg_quota;
pub mod quota;
#[cfg(test)]
mod tests;

pub use audit::{
    redact_audit_json, AuditQueryFilter, InMemoryPlatformAuditStore, NewAuditEvent,
    PlatformAuditStore,
};
pub use auth_store::{PlatformAuthStore, PlatformRoleBinding, VerifiedIdentity};
pub use confirm::{ConfirmChallengeInput, DoubleConfirmService, DEFAULT_CONFIRM_TTL_MS};
pub use error::{now_ms, GovernanceError, GovernanceResult};
pub use external_resources::{
    default_capabilities_for_kind, default_limitations_note, ExternalResourceStore,
    InMemoryExternalResourceStore, RecordWebhookInput, UpsertProviderInput,
    UpsertSandboxInstanceInput, WebhookRecordOutcome,
};
pub use mem_auth::InMemoryPlatformAuthStore;
pub use pg_audit::PgPlatformAuditStore;
pub use pg_auth::PgPlatformAuthStore;
pub use pg_external::PgExternalResourceStore;
pub use pg_quota::PgQuotaLedger;
pub use quota::{
    build_usage_summary, limit_for_dimension, AuthoritativeCounters, InMemoryQuotaLedger,
    QuotaLedger, RecordUsageInput, ReserveOutcome, ReserveQuotaInput, DEFAULT_RESERVATION_TTL_MS,
};
