//! Multi-tenant PostgreSQL `SessionPersistencePort` with composite
//! `(tenant_id, project_id, session_id)` isolation, strict tail sequence check,
//! distributed epoch lease fencing, and Postgres `tsvector` full-text search.

use agistack_core::agent::session::{
    ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionPersistencePort, SessionSeq,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSessionLease {
    pub session_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
    pub lease_expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgSessionSearchHit {
    pub session_id: String,
    pub seq: SessionSeq,
    pub headline: String,
}

#[derive(Clone)]
pub struct PgSessionStore {
    pool: PgPool,
    tenant_id: String,
    project_id: String,
}

impl PgSessionStore {
    pub fn new(pool: PgPool, tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_id: tenant_id.into(),
            project_id: project_id.into(),
        }
    }

    /// Acquire or renew a fenced distributed writer lease for a session.
    pub async fn acquire_lease(
        &self,
        session_id: &str,
        owner: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> CoreResult<Option<PgSessionLease>> {
        let expires = now_ms.saturating_add(ttl_ms.max(1000));
        let row = sqlx::query(
            "INSERT INTO session_headers
             (tenant_id, project_id, session_id, format_version, inherited_event_count,
              lease_owner, lease_epoch, lease_expires_at_ms, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, 3, 0, $4, 1, $5, $6, $6)
             ON CONFLICT (tenant_id, project_id, session_id) DO UPDATE SET
               lease_owner = EXCLUDED.lease_owner,
               lease_epoch = session_headers.lease_epoch + 1,
               lease_expires_at_ms = EXCLUDED.lease_expires_at_ms,
               updated_at_ms = EXCLUDED.updated_at_ms
             WHERE session_headers.lease_owner IS NULL
                OR session_headers.lease_owner = EXCLUDED.lease_owner
                OR session_headers.lease_expires_at_ms < $6
             RETURNING lease_owner, lease_epoch, lease_expires_at_ms",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .bind(owner)
        .bind(expires)
        .bind(now_ms)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("acquire pg lease: {e}")))?;

        Ok(row.map(|r| PgSessionLease {
            session_id: session_id.to_string(),
            lease_owner: r.get("lease_owner"),
            lease_epoch: r.get("lease_epoch"),
            lease_expires_at_ms: r.get("lease_expires_at_ms"),
        }))
    }

    /// Release a lease only if both owner and epoch match (fenced release).
    pub async fn release_lease(
        &self,
        session_id: &str,
        owner: &str,
        epoch: i64,
    ) -> CoreResult<bool> {
        let res = sqlx::query(
            "UPDATE session_headers
             SET lease_owner = NULL, lease_expires_at_ms = NULL
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
               AND lease_owner = $4 AND lease_epoch = $5",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .bind(owner)
        .bind(epoch)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("release pg lease: {e}")))?;
        Ok(res.rows_affected() > 0)
    }

    /// Full-text search across project sessions via Postgres `tsvector` GIN index.
    pub async fn search_sessions(
        &self,
        query: &str,
        limit: i64,
    ) -> CoreResult<Vec<PgSessionSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT session_id, seq,
                    ts_headline('simple', search_text, plainto_tsquery('simple', $3)) AS headline
             FROM session_events
             WHERE tenant_id = $1 AND project_id = $2
               AND search_tsv @@ plainto_tsquery('simple', $3)
             ORDER BY timestamp_ms DESC
             LIMIT $4",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(trimmed)
        .bind(limit.max(1))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg session search: {e}")))?;

        Ok(rows
            .into_iter()
            .map(|r| PgSessionSearchHit {
                session_id: r.get("session_id"),
                seq: r.get::<i64, _>("seq") as u64,
                headline: r.get("headline"),
            })
            .collect())
    }
}

fn extract_search_text(payload: &SessionEventPayload) -> String {
    let blocks: &[ContentBlock] = match payload {
        SessionEventPayload::UserMessage { content, .. }
        | SessionEventPayload::AssistantMessage { content, .. }
        | SessionEventPayload::SystemMessage { content, .. }
        | SessionEventPayload::ToolResult { content, .. } => content,
        SessionEventPayload::ToolCall {
            name,
            raw_arguments,
            ..
        } => return format!("{name} {raw_arguments}"),
        _ => return String::new(),
    };
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
            ContentBlock::ImageRef { .. } | ContentBlock::Thinking { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[async_trait]
impl SessionPersistencePort for PgSessionStore {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg tx begin: {e}")))?;
        let now_ms = events.last().map(|e| e.timestamp_ms as i64).unwrap_or(0);

        // Upsert header and lock row FOR UPDATE to serialize concurrent appenders.
        sqlx::query(
            "INSERT INTO session_headers
             (tenant_id, project_id, session_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, 3, 0, $4, $4)
             ON CONFLICT (tenant_id, project_id, session_id) DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert header: {e}")))?;

        sqlx::query(
            "SELECT session_id FROM session_headers
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
             FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lock header: {e}")))?;

        let current_len: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM session_events
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg count events: {e}")))?;

        for (idx, event) in events.iter().enumerate() {
            let expected = current_len as u64 + idx as u64;
            if event.seq != expected {
                return Err(CoreError::Storage(format!(
                    "expected seq {expected} for session {session_id}, got {}",
                    event.seq
                )));
            }
        }

        for event in events {
            let envelope_json = serde_json::to_value(event)
                .map_err(|e| CoreError::Storage(format!("serialize event: {e}")))?;
            let search_text = extract_search_text(&event.payload);
            sqlx::query(
                "INSERT INTO session_events
                 (tenant_id, project_id, session_id, seq, timestamp_ms, envelope_json, search_text)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(&self.tenant_id)
            .bind(&self.project_id)
            .bind(session_id)
            .bind(event.seq as i64)
            .bind(event.timestamp_ms as i64)
            .bind(envelope_json)
            .bind(search_text)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg insert event: {e}")))?;
        }

        sqlx::query(
            "UPDATE session_headers SET updated_at_ms = $4
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg touch header: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit: {e}")))?;
        Ok(())
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let rows = sqlx::query(
            "SELECT envelope_json FROM session_events
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
             ORDER BY seq ASC",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg load events: {e}")))?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let val: serde_json::Value = row.get("envelope_json");
            let env: SessionEventEnvelope = serde_json::from_value(val)
                .map_err(|e| CoreError::Storage(format!("corrupt pg event json: {e}")))?;
            events.push(env);
        }
        Ok(events)
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let rows = sqlx::query(
            "SELECT session_id FROM session_headers
             WHERE tenant_id = $1 AND project_id = $2
             ORDER BY updated_at_ms DESC, session_id ASC",
        )
        .bind(&self.tenant_id)
        .bind(&self.project_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list sessions: {e}")))?;
        Ok(rows.into_iter().map(|r| r.get("session_id")).collect())
    }
}
