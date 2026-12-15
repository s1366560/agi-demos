//! PostgreSQL-backed durable ledger for `spill_reservations` coordinating
//! S3 spill object uploads, integrity verification, and session cleanup.

use agistack_core::ports::{CoreError, CoreResult};
use sqlx::{PgPool, Row};

use crate::sql_util::{normalize_project, normalize_tenant};

/// Durable reservation record corresponding to a row in `spill_reservations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgSpillReservation {
    pub tenant_id: String,
    pub project_id: String,
    pub session_id: String,
    pub spill_id: String,
    pub object_key: String,
    pub byte_len: u64,
    pub sha256_hex: String,
    pub created_at_ms: i64,
}

/// Outcome of an atomic spill reservation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PgSpillReserveOutcome {
    /// New reservation row was inserted.
    Reserved,
    /// Identical reservation `(object_key, byte_len, sha256_hex)` already exists.
    AlreadyExists(PgSpillReservation),
    /// Conflicting reservation exists with different key, length, or digest.
    Conflict,
}

/// PostgreSQL adapter over the `spill_reservations` table.
#[derive(Clone)]
pub struct PgSpillReservationStore {
    pool: PgPool,
}

impl PgSpillReservationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn reserve(&self, rec: &PgSpillReservation) -> CoreResult<PgSpillReserveOutcome> {
        let tenant_id = normalize_tenant(&rec.tenant_id);
        let project_id = normalize_project(&rec.project_id);
        let byte_len = i64::try_from(rec.byte_len)
            .map_err(|_| CoreError::Storage("spill byte_len exceeds i64 range".into()))?;

        let inserted = sqlx::query(
            "INSERT INTO spill_reservations
                (tenant_id, project_id, session_id, spill_id, object_key, byte_len, sha256_hex, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (tenant_id, project_id, session_id, spill_id) DO NOTHING
             RETURNING spill_id",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(&rec.session_id)
        .bind(&rec.spill_id)
        .bind(&rec.object_key)
        .bind(byte_len)
        .bind(&rec.sha256_hex)
        .bind(rec.created_at_ms)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("reserve pg spill: {e}")))?;

        if inserted.is_some() {
            return Ok(PgSpillReserveOutcome::Reserved);
        }

        let Some(existing) = self
            .lookup(&tenant_id, &project_id, &rec.session_id, &rec.spill_id)
            .await?
        else {
            return Err(CoreError::Storage(
                "spill reservation concurrently removed during conflict check".into(),
            ));
        };

        if existing.object_key == rec.object_key
            && existing.byte_len == rec.byte_len
            && existing.sha256_hex == rec.sha256_hex
        {
            Ok(PgSpillReserveOutcome::AlreadyExists(existing))
        } else {
            Ok(PgSpillReserveOutcome::Conflict)
        }
    }

    pub async fn lookup(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
        spill_id: &str,
    ) -> CoreResult<Option<PgSpillReservation>> {
        let tenant_id = normalize_tenant(tenant_id);
        let project_id = normalize_project(project_id);
        let row = sqlx::query(
            "SELECT tenant_id, project_id, session_id, spill_id, object_key,
                    byte_len, sha256_hex, created_at_ms
             FROM spill_reservations
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3 AND spill_id = $4",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(session_id)
        .bind(spill_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("lookup pg spill reservation: {e}")))?;

        Ok(row.map(|r| PgSpillReservation {
            tenant_id: r.get("tenant_id"),
            project_id: r.get("project_id"),
            session_id: r.get("session_id"),
            spill_id: r.get("spill_id"),
            object_key: r.get("object_key"),
            byte_len: r.get::<i64, _>("byte_len").max(0) as u64,
            sha256_hex: r.get("sha256_hex"),
            created_at_ms: r.get("created_at_ms"),
        }))
    }

    pub async fn delete(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
        spill_id: &str,
    ) -> CoreResult<bool> {
        let tenant_id = normalize_tenant(tenant_id);
        let project_id = normalize_project(project_id);
        let res = sqlx::query(
            "DELETE FROM spill_reservations
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3 AND spill_id = $4",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(session_id)
        .bind(spill_id)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("delete pg spill reservation: {e}")))?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn delete_for_session(
        &self,
        tenant_id: &str,
        project_id: &str,
        session_id: &str,
    ) -> CoreResult<Vec<String>> {
        let tenant_id = normalize_tenant(tenant_id);
        let project_id = normalize_project(project_id);
        let rows = sqlx::query(
            "DELETE FROM spill_reservations
             WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3
             RETURNING object_key",
        )
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(session_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("delete pg session spill reservations: {e}")))?;

        Ok(rows.into_iter().map(|r| r.get("object_key")).collect())
    }
}
