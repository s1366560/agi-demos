//! Strong-reference artifact pins (`plugin_artifact_pins`) and serialized project-wide
//! `backup_snapshot` freeze barrier (RFC 0001 v1.1 Sections 5.4 & 8.2).
//!
//! Deadlock-free total lock order across all plugin artifact & GC transactions:
//! `gc_barrier_xact_lock(project_id)` -> `plugin_artifacts` -> `plugin_s3_gc_queue`.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgRow, Row};

use crate::sql_util::advisory_lock_key;

use super::{
    is_pg_foreign_key_violation, validate_archive_sha256, PgPluginRegistryStore, PluginPinKind,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginArtifactPinRecord {
    pub project_id: String,
    pub pin_id: String,
    pub pin_kind: PluginPinKind,
    pub archive_sha256: Option<String>,
    pub holder_id: String,
    pub expires_at_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct AcquirePinInput {
    pub pin_id: String,
    pub pin_kind: PluginPinKind,
    /// `None` for project-wide `backup_snapshot` barrier; `Some(sha256)` for artifact-scoped
    /// pin protected by composite active-state FK (`ON DELETE RESTRICT ON UPDATE RESTRICT`).
    pub archive_sha256: Option<String>,
    pub holder_id: String,
    pub expires_at_ms: i64,
    pub now_ms: i64,
}

/// Outcome of serialized project-wide `backup_snapshot` barrier acquisition.
///
/// Once returned, the barrier pin is committed so zero new Stage 1 tombstones or Stage 2 S3
/// deletion leases can start. Backups must wait until `is_quiesced()` (`in_flight_gc_deletions == 0`,
/// checked via [`PgPluginRegistryStore::has_in_flight_gc_deletions`]) before running `pg_dump`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupBarrierStatus {
    pub pin: PluginArtifactPinRecord,
    pub in_flight_gc_deletions: u64,
}

impl BackupBarrierStatus {
    pub fn is_quiesced(&self) -> bool {
        self.in_flight_gc_deletions == 0
    }
}

fn map_pin_row(row: &PgRow) -> CoreResult<PluginArtifactPinRecord> {
    let kind_raw: String = row.get("pin_kind");
    Ok(PluginArtifactPinRecord {
        project_id: row.get("project_id"),
        pin_id: row.get("pin_id"),
        pin_kind: PluginPinKind::parse(&kind_raw)?,
        archive_sha256: row.get("archive_sha256"),
        holder_id: row.get("holder_id"),
        expires_at_ms: row.get("expires_at_ms"),
        created_at_ms: row.get("created_at_ms"),
    })
}

impl PgPluginRegistryStore {
    pub(crate) fn gc_barrier_lock_key(&self) -> i64 {
        advisory_lock_key("plugin_gc_barrier", &self.project_id)
    }

    fn validate_pin_input(input: &AcquirePinInput) -> CoreResult<()> {
        if input.pin_id.trim().is_empty() || input.holder_id.trim().is_empty() {
            return Err(CoreError::Plan(
                "plugin artifact pin_id and holder_id must be non-empty".into(),
            ));
        }
        if let Some(sha) = input.archive_sha256.as_deref() {
            validate_archive_sha256(sha)?;
        } else if input.pin_kind != PluginPinKind::BackupSnapshot {
            return Err(CoreError::Plan(
                "rollback_hold and policy_hold pins require a non-empty archive_sha256".into(),
            ));
        }
        Ok(())
    }

    /// Atomically install a project-wide `backup_snapshot` freeze barrier serialized against
    /// Stage 1 tombstoning and Stage 2 S3 deletion claims via per-project advisory lock.
    ///
    /// Returns [`BackupBarrierStatus`] with the exact count of already in-flight Stage 2 S3
    /// deletion leases so the backup coordinator can wait for drain (`in_flight_gc_deletions == 0`)
    /// before taking `pg_dump`, guaranteeing zero new GC claims can start in the meantime.
    pub async fn acquire_backup_barrier(
        &self,
        input: &AcquirePinInput,
    ) -> CoreResult<BackupBarrierStatus> {
        Self::validate_pin_input(input)?;
        if input.pin_kind != PluginPinKind::BackupSnapshot {
            return Err(CoreError::Plan(
                "acquire_backup_barrier requires pin_kind = backup_snapshot".into(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg acquire backup barrier tx: {e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.gc_barrier_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock gc barrier: {e}")))?;

        let row = sqlx::query(
            "INSERT INTO plugin_artifact_pins
                (project_id, pin_id, pin_kind, required_gc_state, archive_sha256, holder_id, expires_at_ms, created_at_ms)
             VALUES ($1, $2, 'backup_snapshot', 'active', $3, $4, $5, $6)
             ON CONFLICT (project_id, pin_id) DO UPDATE SET
                pin_kind = EXCLUDED.pin_kind,
                archive_sha256 = EXCLUDED.archive_sha256,
                holder_id = EXCLUDED.holder_id,
                expires_at_ms = EXCLUDED.expires_at_ms
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(input.pin_id.trim())
        .bind(input.archive_sha256.as_deref())
        .bind(input.holder_id.trim())
        .bind(input.expires_at_ms)
        .bind(input.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            if is_pg_foreign_key_violation(&e) {
                CoreError::Plan(format!(
                    "cannot pin non-active or missing plugin artifact: {e}"
                ))
            } else {
                CoreError::Storage(format!("pg insert backup barrier pin: {e}"))
            }
        })?;
        let pin = map_pin_row(&row)?;

        let in_flight: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_s3_gc_queue
             WHERE project_id = $1
               AND lease_expires_at_ms IS NOT NULL
               AND lease_expires_at_ms > $2",
        )
        .bind(&self.project_id)
        .bind(input.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg count in-flight gc deletions: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit backup barrier: {e}")))?;
        Ok(BackupBarrierStatus {
            pin,
            in_flight_gc_deletions: in_flight.max(0) as u64,
        })
    }

    /// Acquire a strong-reference pin or (when zero S3 GC deletions are in flight) a quiesced
    /// `backup_snapshot` barrier.
    ///
    /// For `BackupSnapshot`, acquires the per-project GC barrier advisory lock and fails closed
    /// without committing the pin if any Stage 2 S3 deletion lease is still in flight; backup
    /// orchestrators that need to freeze-then-drain should use [`Self::acquire_backup_barrier`].
    pub async fn acquire_pin(
        &self,
        input: &AcquirePinInput,
    ) -> CoreResult<PluginArtifactPinRecord> {
        Self::validate_pin_input(input)?;
        if input.pin_kind == PluginPinKind::BackupSnapshot {
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| CoreError::Storage(format!("pg acquire backup pin tx: {e}")))?;
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(self.gc_barrier_lock_key())
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg lock gc barrier: {e}")))?;

            let in_flight: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM plugin_s3_gc_queue
                 WHERE project_id = $1
                   AND lease_expires_at_ms IS NOT NULL
                   AND lease_expires_at_ms > $2",
            )
            .bind(&self.project_id)
            .bind(input.now_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg check in-flight gc deletions: {e}")))?;
            if in_flight > 0 {
                tx.rollback().await.map_err(|e| {
                    CoreError::Storage(format!("pg rollback unquiesced backup pin: {e}"))
                })?;
                return Err(CoreError::Storage(format!(
                    "cannot acknowledge backup_snapshot barrier while {in_flight} in-flight S3 GC deletion(s) remain active; use acquire_backup_barrier and wait for drain"
                )));
            }

            let row = sqlx::query(
                "INSERT INTO plugin_artifact_pins
                    (project_id, pin_id, pin_kind, required_gc_state, archive_sha256, holder_id, expires_at_ms, created_at_ms)
                 VALUES ($1, $2, 'backup_snapshot', 'active', $3, $4, $5, $6)
                 ON CONFLICT (project_id, pin_id) DO UPDATE SET
                    pin_kind = EXCLUDED.pin_kind,
                    archive_sha256 = EXCLUDED.archive_sha256,
                    holder_id = EXCLUDED.holder_id,
                    expires_at_ms = EXCLUDED.expires_at_ms
                 RETURNING *",
            )
            .bind(&self.project_id)
            .bind(input.pin_id.trim())
            .bind(input.archive_sha256.as_deref())
            .bind(input.holder_id.trim())
            .bind(input.expires_at_ms)
            .bind(input.now_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| {
                if is_pg_foreign_key_violation(&e) {
                    CoreError::Plan(format!(
                        "cannot pin non-active or missing plugin artifact: {e}"
                    ))
                } else {
                    CoreError::Storage(format!("pg acquire backup pin: {e}"))
                }
            })?;
            let pin = map_pin_row(&row)?;
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg commit backup pin: {e}")))?;
            return Ok(pin);
        }

        let row = sqlx::query(
            "INSERT INTO plugin_artifact_pins
                (project_id, pin_id, pin_kind, required_gc_state, archive_sha256, holder_id, expires_at_ms, created_at_ms)
             VALUES ($1, $2, $3, 'active', $4, $5, $6, $7)
             ON CONFLICT (project_id, pin_id) DO UPDATE SET
                pin_kind = EXCLUDED.pin_kind,
                archive_sha256 = EXCLUDED.archive_sha256,
                holder_id = EXCLUDED.holder_id,
                expires_at_ms = EXCLUDED.expires_at_ms
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(input.pin_id.trim())
        .bind(input.pin_kind.as_str())
        .bind(input.archive_sha256.as_deref())
        .bind(input.holder_id.trim())
        .bind(input.expires_at_ms)
        .bind(input.now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| {
            if is_pg_foreign_key_violation(&e) {
                CoreError::Plan(format!(
                    "cannot pin non-active or missing plugin artifact: {e}"
                ))
            } else {
                CoreError::Storage(format!("pg acquire plugin artifact pin: {e}"))
            }
        })?;
        map_pin_row(&row)
    }

    pub async fn release_pin(&self, pin_id: &str) -> CoreResult<bool> {
        let done = sqlx::query(
            "DELETE FROM plugin_artifact_pins
             WHERE project_id = $1 AND pin_id = $2",
        )
        .bind(&self.project_id)
        .bind(pin_id.trim())
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg release plugin artifact pin: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Reap expired leaked pins (`expires_at_ms <= now_ms`) so composite FKs only hold
    /// live references while keeping normal backup/rollback correctness pin-driven.
    pub async fn prune_expired_pins(&self, now_ms: i64) -> CoreResult<u64> {
        let done = sqlx::query(
            "DELETE FROM plugin_artifact_pins
             WHERE project_id = $1 AND expires_at_ms <= $2",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg prune expired plugin pins: {e}")))?;
        Ok(done.rows_affected())
    }

    /// Count active in-flight Stage 2 S3 deletion leases for this project at `now_ms`.
    pub async fn has_in_flight_gc_deletions(&self, now_ms: i64) -> CoreResult<u64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_s3_gc_queue
             WHERE project_id = $1
               AND lease_expires_at_ms IS NOT NULL
               AND lease_expires_at_ms > $2",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg count in-flight gc deletions: {e}")))?;
        Ok(count.max(0) as u64)
    }

    /// Returns `true` when any unexpired `backup_snapshot` barrier is active for this project,
    /// freezing both Stage 1 tombstoning and Stage 2 physical S3 deletion claims.
    pub async fn has_active_backup_barrier(&self, now_ms: i64) -> CoreResult<bool> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM plugin_artifact_pins
                WHERE project_id = $1
                  AND pin_kind = 'backup_snapshot'
                  AND expires_at_ms > $2
             )",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg check backup barrier: {e}")))?;
        Ok(exists)
    }
}
