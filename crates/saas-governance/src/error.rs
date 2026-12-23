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

fn classify_fk_entity(constraint: Option<&str>) -> &'static str {
    let Some(name) = constraint else {
        return "record";
    };
    let lower = name.to_ascii_lowercase();
    // Match the FK column token first (PostgreSQL names inline FKs `<table>_<col>_fkey`),
    // because constraints like `tenant_memberships_user_id_fkey` contain `"tenant"` in the
    // table prefix even when the violated FK column is `user_id`.
    if lower.contains("_tenant_id") || lower.starts_with("tenant_id") {
        "tenant"
    } else if lower.contains("_user_id") || lower.starts_with("user_id") {
        "user"
    } else if lower.contains("_provider_id") || lower.starts_with("provider_id") {
        "provider"
    } else if lower.contains("tenant") {
        "tenant"
    } else if lower.contains("user") {
        "user"
    } else if lower.contains("provider") {
        "provider"
    } else {
        "record"
    }
}

/// Map PostgreSQL `sqlx::Error` codes into canonical business [`GovernanceError`] variants:
/// - `23505` (`unique_violation`) -> [`GovernanceError::Conflict`]
/// - `23503` (`foreign_key_violation`) -> [`GovernanceError::NotFound`]
/// - all other errors -> [`GovernanceError::Storage`]
pub(crate) fn map_pg_err(ctx: &str, err: sqlx::Error) -> GovernanceError {
    if let sqlx::Error::Database(ref db_err) = err {
        match db_err.code().as_deref() {
            Some("23505") => {
                return GovernanceError::Conflict(format!("{ctx}: duplicate record"));
            }
            Some("23503") => {
                let entity = classify_fk_entity(db_err.constraint());
                return GovernanceError::NotFound(format!("{ctx}: referenced {entity} not found"));
            }
            _ => {}
        }
    }
    GovernanceError::Storage(format!("{ctx}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::classify_fk_entity;

    #[test]
    fn fk_entity_classification_prioritizes_column_over_table_prefix() {
        assert_eq!(
            classify_fk_entity(Some("tenant_memberships_user_id_fkey")),
            "user"
        );
        assert_eq!(
            classify_fk_entity(Some("tenant_memberships_tenant_id_fkey")),
            "tenant"
        );
        assert_eq!(classify_fk_entity(Some("memberships_user_id_fkey")), "user");
        assert_eq!(
            classify_fk_entity(Some("user_sessions_tenant_id_fkey")),
            "tenant"
        );
        assert_eq!(classify_fk_entity(Some("api_keys_user_id_fkey")), "user");
        assert_eq!(
            classify_fk_entity(Some("external_sandbox_instances_provider_id_fkey")),
            "provider"
        );
        assert_eq!(
            classify_fk_entity(Some("external_sandbox_instances_tenant_id_fkey")),
            "tenant"
        );
        assert_eq!(classify_fk_entity(None), "record");
    }
}
