//! Multi-replica PostgreSQL encrypted secret ciphertext store backed by
//! `plugin_encrypted_secrets` (`0013_cloud_multi_replica_state.sql`).
//!
//! Stores strictly AEAD ciphertext envelopes produced by `agistack_vault_auth::SecretCipher`
//! keyed by `record_key` (which also serves as AES-256-GCM AAD).

use agistack_core::ports::{CoreError, CoreResult};
use sqlx::PgPool;

use crate::sql_util::{escape_like_pattern, now_epoch_ms};

const MAX_RECORD_KEY_LENGTH: usize = 512;

/// PostgreSQL-backed encrypted plugin secret store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgSecretStore {
    pool: PgPool,
}

impl PgSecretStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn get(&self, record_key: &str) -> CoreResult<Option<String>> {
        validate_record_key(record_key)?;
        let value: Option<String> = sqlx::query_scalar(
            "SELECT encrypted_value FROM plugin_encrypted_secrets WHERE record_key = $1",
        )
        .bind(record_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg secret get: {e}")))?;
        Ok(value)
    }

    pub async fn put(&self, record_key: &str, encrypted_value: &str) -> CoreResult<()> {
        validate_record_key(record_key)?;
        if encrypted_value.is_empty() {
            return Err(CoreError::Plan(
                "encrypted secret value cannot be empty".into(),
            ));
        }
        let now = now_epoch_ms();
        sqlx::query(
            "INSERT INTO plugin_encrypted_secrets (record_key, encrypted_value, updated_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (record_key) DO UPDATE SET
               encrypted_value = EXCLUDED.encrypted_value,
               updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(record_key)
        .bind(encrypted_value)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg secret put: {e}")))?;
        Ok(())
    }

    pub async fn delete(&self, record_key: &str) -> CoreResult<bool> {
        validate_record_key(record_key)?;
        let done = sqlx::query("DELETE FROM plugin_encrypted_secrets WHERE record_key = $1")
            .bind(record_key)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg secret delete: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// List all stored record keys starting with `prefix` in lexicographic order.
    ///
    /// Escapes SQL `LIKE` metacharacters (`\`, `%`, `_`) and double-checks
    /// `key.starts_with(prefix)` in Rust so wildcards never widen the result set.
    pub async fn list_keys_with_prefix(&self, prefix: &str) -> CoreResult<Vec<String>> {
        if prefix.chars().any(char::is_control) {
            return Err(CoreError::Plan(
                "secret prefix cannot contain control characters".into(),
            ));
        }
        let pattern = format!("{}%", escape_like_pattern(prefix));
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT record_key FROM plugin_encrypted_secrets
             WHERE record_key LIKE $1 ESCAPE '\\'
             ORDER BY record_key ASC",
        )
        .bind(&pattern)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg secret list prefix: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|(k,)| k)
            .filter(|k| k.starts_with(prefix))
            .collect())
    }

    /// Delete every stored secret whose `record_key` starts with a non-empty `prefix`.
    pub async fn delete_with_prefix(&self, prefix: &str) -> CoreResult<u64> {
        if prefix.is_empty() || prefix.chars().any(char::is_control) {
            return Err(CoreError::Plan(
                "secret purge prefix must be non-empty and contain no control characters".into(),
            ));
        }
        let pattern = format!("{}%", escape_like_pattern(prefix));
        let done = sqlx::query(
            "DELETE FROM plugin_encrypted_secrets
             WHERE record_key LIKE $1 ESCAPE '\\'",
        )
        .bind(&pattern)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg secret delete prefix: {e}")))?;
        Ok(done.rows_affected())
    }
}

fn validate_record_key(record_key: &str) -> CoreResult<()> {
    if record_key.is_empty()
        || record_key.len() > MAX_RECORD_KEY_LENGTH
        || record_key.chars().any(char::is_control)
    {
        return Err(CoreError::Plan("secret record key is invalid".into()));
    }
    Ok(())
}
