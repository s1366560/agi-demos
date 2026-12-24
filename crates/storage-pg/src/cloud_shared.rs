//! Multi-replica Cloud PostgreSQL shared stores for WS/SSE tickets, attachment metadata,
//! and runtime audit events (`0012_cloud_shared_state.sql`).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{normalize_project, now_epoch_ms};

/// PostgreSQL-backed atomic single-use WebSocket/SSE ticket store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgWsTicketStore {
    pool: PgPool,
}

impl PgWsTicketStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn insert(
        &self,
        ticket_hash: &str,
        principal_json: &Value,
        expires_at_ms: i64,
    ) -> CoreResult<()> {
        let now = now_epoch_ms();
        // Opportunistically prune expired tickets to keep table compact.
        let _ = sqlx::query("DELETE FROM ws_tickets WHERE expires_at_ms < $1")
            .bind(now)
            .execute(&self.pool)
            .await;

        sqlx::query(
            "INSERT INTO ws_tickets (ticket_hash, principal_json, expires_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (ticket_hash) DO UPDATE SET
               principal_json = EXCLUDED.principal_json,
               expires_at_ms = EXCLUDED.expires_at_ms",
        )
        .bind(ticket_hash)
        .bind(principal_json)
        .bind(expires_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert ws ticket: {e}")))?;
        Ok(())
    }

    /// Atomically consume a ticket across all replicas; returns `Some(principal_json)`
    /// strictly once iff the ticket existed, has not been consumed, and has not expired.
    pub async fn consume(&self, ticket_hash: &str, now_ms: i64) -> CoreResult<Option<Value>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg consume ws ticket tx: {e}")))?;
        let row: Option<(Value, i64)> = sqlx::query_as(
            "DELETE FROM ws_tickets
             WHERE ticket_hash = $1
             RETURNING principal_json, expires_at_ms",
        )
        .bind(ticket_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg consume ws ticket: {e}")))?;
        let Some((principal_json, expires_at_ms)) = row else {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg consume ws ticket commit: {e}")))?;
            return Ok(None);
        };
        let inserted = sqlx::query(
            "INSERT INTO consumed_ws_tickets (ticket_hash, consumed_at_ms, expires_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (ticket_hash) DO NOTHING",
        )
        .bind(ticket_hash)
        .bind(now_ms)
        .bind(expires_at_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg record consumed ws ticket: {e}")))?;
        let _ = sqlx::query("DELETE FROM consumed_ws_tickets WHERE expires_at_ms < $1")
            .bind(now_ms)
            .execute(&mut *tx)
            .await;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg consume ws ticket commit: {e}")))?;
        if inserted.rows_affected() == 1 && now_ms <= expires_at_ms {
            Ok(Some(principal_json))
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPgAttachment {
    pub id: String,
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub sha256: String,
    pub object_key: String,
    pub created_at_ms: i64,
}

/// PostgreSQL metadata index for S3-backed content-addressed session attachments.
#[derive(Clone)]
pub struct PgAttachmentMetadataStore {
    pool: PgPool,
    project_id: String,
    tenant_id: Option<String>,
}

impl PgAttachmentMetadataStore {
    pub fn new(pool: PgPool, project_id: &str) -> Self {
        Self {
            pool,
            project_id: normalize_project(project_id),
            tenant_id: None,
        }
    }

    /// Scope writes to an explicit tenant ID instead of deriving attribution solely from `session_headers`.
    pub fn with_tenant(mut self, tenant_id: impl Into<String>) -> Self {
        let trimmed = tenant_id.into().trim().to_string();
        self.tenant_id = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    pub async fn insert(&self, record: &StoredPgAttachment) -> CoreResult<()> {
        sqlx::query(
            "INSERT INTO attachments
                (id, project_id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms, tenant_id)
             VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9,
                COALESCE(
                    $10,
                    (
                        SELECT CASE WHEN COUNT(DISTINCT sh.tenant_id) = 1 THEN MIN(sh.tenant_id) END
                        FROM session_headers sh
                        WHERE sh.project_id = $2 AND sh.session_id = $3
                    )
                )
             )",
        )
        .bind(&record.id)
        .bind(&self.project_id)
        .bind(&record.session_id)
        .bind(&record.filename)
        .bind(&record.mime_type)
        .bind(record.byte_size as i64)
        .bind(&record.sha256)
        .bind(&record.object_key)
        .bind(record.created_at_ms)
        .bind(&self.tenant_id)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert attachment metadata: {e}")))?;
        Ok(())
    }

    pub async fn get_meta(&self, id: &str) -> CoreResult<Option<StoredPgAttachment>> {
        let row = sqlx::query(
            "SELECT id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms
             FROM attachments
             WHERE project_id = $1 AND id = $2",
        )
        .bind(&self.project_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get attachment metadata: {e}")))?;

        Ok(row.map(|r| StoredPgAttachment {
            id: r.get("id"),
            session_id: r.get("session_id"),
            filename: r.get("filename"),
            mime_type: r.get("mime_type"),
            byte_size: r.get::<i64, _>("byte_size").max(0) as u64,
            sha256: r.get("sha256"),
            object_key: r.get("object_key"),
            created_at_ms: r.get("created_at_ms"),
        }))
    }

    pub async fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<StoredPgAttachment>> {
        let rows = sqlx::query(
            "SELECT id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms
             FROM attachments
             WHERE project_id = $1 AND session_id = $2
             ORDER BY created_at_ms DESC, id ASC",
        )
        .bind(&self.project_id)
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list attachments: {e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| StoredPgAttachment {
                id: r.get("id"),
                session_id: r.get("session_id"),
                filename: r.get("filename"),
                mime_type: r.get("mime_type"),
                byte_size: r.get::<i64, _>("byte_size").max(0) as u64,
                sha256: r.get("sha256"),
                object_key: r.get("object_key"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect())
    }

    pub async fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM attachments
                WHERE project_id = $1 AND session_id = $2 AND id = $3
             )",
        )
        .bind(&self.project_id)
        .bind(session_id)
        .bind(media_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg check attachment exists: {e}")))?;
        Ok(exists)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPgAuditRow {
    pub id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: Option<String>,
    pub tool_name: Option<String>,
    pub verdict: String,
    pub rationale: String,
    pub latency_ms: u64,
    pub payload_json: Value,
    pub created_at_ms: i64,
}

/// PostgreSQL runtime audit log shared across Cloud replicas.
#[derive(Clone)]
pub struct PgAuditStore {
    pool: PgPool,
    project_id: String,
}

impl PgAuditStore {
    pub fn new(pool: PgPool, project_id: &str) -> Self {
        Self {
            pool,
            project_id: normalize_project(project_id),
        }
    }

    pub async fn insert(&self, row: &StoredPgAuditRow) -> CoreResult<()> {
        sqlx::query(
            "INSERT INTO runtime_audit_events
                (id, project_id, kind, session_id, agent_id, tool_name, verdict, rationale, latency_ms, payload_json, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&row.id)
        .bind(&self.project_id)
        .bind(&row.kind)
        .bind(&row.session_id)
        .bind(&row.agent_id)
        .bind(&row.tool_name)
        .bind(&row.verdict)
        .bind(&row.rationale)
        .bind(row.latency_ms as i64)
        .bind(&row.payload_json)
        .bind(row.created_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert audit event: {e}")))?;
        Ok(())
    }

    pub async fn list_recent(&self, limit: usize) -> CoreResult<Vec<StoredPgAuditRow>> {
        let lim = i64::try_from(limit.max(1)).unwrap_or(100);
        let rows = sqlx::query(
            "SELECT id, kind, session_id, agent_id, tool_name, verdict, rationale, latency_ms, payload_json, created_at_ms
             FROM runtime_audit_events
             WHERE project_id = $1
             ORDER BY created_at_ms DESC, id ASC
             LIMIT $2",
        )
        .bind(&self.project_id)
        .bind(lim)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list audit events: {e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| StoredPgAuditRow {
                id: r.get("id"),
                kind: r.get("kind"),
                session_id: r.get("session_id"),
                agent_id: r.get("agent_id"),
                tool_name: r.get("tool_name"),
                verdict: r.get("verdict"),
                rationale: r.get("rationale"),
                latency_ms: r.get::<i64, _>("latency_ms").max(0) as u64,
                payload_json: r.get("payload_json"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect())
    }
}
