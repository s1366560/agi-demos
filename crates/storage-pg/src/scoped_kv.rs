//! Multi-replica PostgreSQL [`ScopedStoragePort`] backed by `plugin_scoped_kv`.

use std::sync::Arc;

use agistack_runtime::{RuntimeError, RuntimeResult, ScopedStoragePort};
use async_trait::async_trait;
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{advisory_lock_key, escape_like_pattern, now_epoch_ms};

/// PostgreSQL-backed tenant-and-plugin-isolated KV store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgScopedStorage {
    pool: PgPool,
}

impl PgScopedStorage {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Delete every KV entry owned by `plugin_id` across all tenants on uninstall.
    pub async fn purge_plugin(&self, plugin_id: &str) -> RuntimeResult<u64> {
        let res = sqlx::query("DELETE FROM plugin_scoped_kv WHERE plugin_id = $1")
            .bind(plugin_id)
            .execute(&self.pool)
            .await
            .map_err(|e| RuntimeError::Other(format!("pg scoped kv purge_plugin: {e}")))?;
        Ok(res.rows_affected())
    }
}

#[async_trait]
impl ScopedStoragePort for PgScopedStorage {
    async fn append_once(
        &self,
        tenant: &str,
        plugin: &str,
        prefix: &str,
        item: &str,
        value: Value,
        check: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> RuntimeResult<Value> {
        if !check() {
            return Err(RuntimeError::Other("scoped storage grant revoked".into()));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| RuntimeError::Other(format!("pg scoped kv append_once tx: {e}")))?;

        let lock_key = advisory_lock_key(&format!("{tenant}:{plugin}"), prefix);
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| RuntimeError::Other(format!("pg scoped kv lock: {e}")))?;

        if !check() {
            return Err(RuntimeError::Other("scoped storage grant revoked".into()));
        }

        let like_pattern = format!("{}%", escape_like_pattern(prefix));
        let rows = sqlx::query(
            "SELECT key, value_json FROM plugin_scoped_kv
             WHERE tenant_id = $1 AND plugin_id = $2 AND key LIKE $3 ESCAPE '\\'
             ORDER BY key ASC",
        )
        .bind(tenant)
        .bind(plugin)
        .bind(&like_pattern)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv scan: {e}")))?;

        let item_suffix = format!(":{item}");
        let mut next_seq: u64 = 0;
        for row in rows {
            let k: String = row.get("key");
            if let Some(rest) = k.strip_prefix(prefix) {
                if rest.ends_with(&item_suffix) {
                    let existing: Value = row.get("value_json");
                    tx.commit().await.map_err(|e| {
                        RuntimeError::Other(format!("pg scoped kv commit existing: {e}"))
                    })?;
                    return Ok(existing);
                }
                if let Some((seq_str, _)) = rest.split_once(':') {
                    if let Ok(seq) = seq_str.parse::<u64>() {
                        next_seq = next_seq.max(seq.saturating_add(1));
                    }
                }
            }
        }

        let new_key = format!("{prefix}{next_seq:016}:{item}");
        sqlx::query(
            "INSERT INTO plugin_scoped_kv (tenant_id, plugin_id, key, value_json, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(tenant)
        .bind(plugin)
        .bind(&new_key)
        .bind(&value)
        .bind(now_epoch_ms())
        .execute(&mut *tx)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv insert append_once: {e}")))?;

        if !check() {
            return Err(RuntimeError::Other("scoped storage grant revoked".into()));
        }

        tx.commit()
            .await
            .map_err(|e| RuntimeError::Other(format!("pg scoped kv commit: {e}")))?;
        Ok(value)
    }

    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>> {
        let row: Option<(Value,)> = sqlx::query_as(
            "SELECT value_json FROM plugin_scoped_kv
             WHERE tenant_id = $1 AND plugin_id = $2 AND key = $3",
        )
        .bind(tenant_id)
        .bind(plugin_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv get: {e}")))?;
        Ok(row.map(|(v,)| v))
    }

    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()> {
        sqlx::query(
            "INSERT INTO plugin_scoped_kv (tenant_id, plugin_id, key, value_json, updated_at_ms)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (tenant_id, plugin_id, key) DO UPDATE SET
               value_json = EXCLUDED.value_json,
               updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(tenant_id)
        .bind(plugin_id)
        .bind(key)
        .bind(value)
        .bind(now_epoch_ms())
        .execute(&self.pool)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv set: {e}")))?;
        Ok(())
    }

    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let res = sqlx::query(
            "DELETE FROM plugin_scoped_kv
             WHERE tenant_id = $1 AND plugin_id = $2 AND key = $3",
        )
        .bind(tenant_id)
        .bind(plugin_id)
        .bind(key)
        .execute(&self.pool)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv delete: {e}")))?;
        Ok(res.rows_affected() > 0)
    }

    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        let like_pattern = format!("{}%", escape_like_pattern(prefix));
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT key FROM plugin_scoped_kv
             WHERE tenant_id = $1 AND plugin_id = $2 AND key LIKE $3 ESCAPE '\\'
             ORDER BY key ASC",
        )
        .bind(tenant_id)
        .bind(plugin_id)
        .bind(&like_pattern)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| RuntimeError::Other(format!("pg scoped kv list: {e}")))?;
        Ok(rows.into_iter().map(|(k,)| k).collect())
    }
}
