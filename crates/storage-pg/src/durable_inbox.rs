//! PostgreSQL-backed write-ahead pending inbox store backing `DurableInboxPort`
//! in Cloud PG+S3 multi-replica deployments.

use agistack_core::ports::{CoreError, CoreResult};
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{normalize_project, normalize_tenant};

#[derive(Debug, Clone)]
pub struct StoredPgDurableInboxRow {
    pub entry_key: String,
    pub session_id: String,
    pub tenant_id: String,
    pub payload_json: Value,
    pub created_at_ms: i64,
}

#[derive(Clone)]
pub struct PgDurableInboxStore {
    pool: PgPool,
    project_id: String,
}

impl PgDurableInboxStore {
    pub fn new(pool: PgPool, project_id: impl Into<String>) -> Self {
        Self {
            pool,
            project_id: normalize_project(&project_id.into()),
        }
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub async fn put(
        &self,
        entry_key: &str,
        session_id: &str,
        tenant_id: &str,
        payload_json: &Value,
        created_at_ms: i64,
    ) -> CoreResult<()> {
        let tenant = normalize_tenant(tenant_id);
        sqlx::query(
            "INSERT INTO durable_inbox_wal
                (project_id, entry_key, session_id, tenant_id, payload_json, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (project_id, entry_key) DO UPDATE SET
                payload_json = EXCLUDED.payload_json,
                created_at_ms = EXCLUDED.created_at_ms",
        )
        .bind(&self.project_id)
        .bind(entry_key)
        .bind(session_id)
        .bind(&tenant)
        .bind(payload_json)
        .bind(created_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("put pg durable inbox entry: {e}")))?;
        Ok(())
    }

    pub async fn delete(&self, entry_key: &str) -> CoreResult<bool> {
        let res =
            sqlx::query("DELETE FROM durable_inbox_wal WHERE project_id = $1 AND entry_key = $2")
                .bind(&self.project_id)
                .bind(entry_key)
                .execute(&self.pool)
                .await
                .map_err(|e| CoreError::Storage(format!("delete pg durable inbox entry: {e}")))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_session(&self, session_id: &str) -> CoreResult<()> {
        sqlx::query("DELETE FROM durable_inbox_wal WHERE project_id = $1 AND session_id = $2")
            .bind(&self.project_id)
            .bind(session_id)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("delete pg durable inbox session: {e}")))?;
        Ok(())
    }

    pub async fn list_all(&self) -> CoreResult<Vec<StoredPgDurableInboxRow>> {
        let rows = sqlx::query(
            "SELECT entry_key, session_id, tenant_id, payload_json, created_at_ms
             FROM durable_inbox_wal
             WHERE project_id = $1
             ORDER BY entry_key ASC",
        )
        .bind(&self.project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("list pg durable inbox entries: {e}")))?;

        Ok(rows
            .into_iter()
            .map(|row| StoredPgDurableInboxRow {
                entry_key: row.get("entry_key"),
                session_id: row.get("session_id"),
                tenant_id: row.get("tenant_id"),
                payload_json: row.get("payload_json"),
                created_at_ms: row.get("created_at_ms"),
            })
            .collect())
    }
}
