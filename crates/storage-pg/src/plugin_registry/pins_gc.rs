//! Strong-reference artifact pins (`plugin_artifact_pins`), three-stage tombstone GC
//! outbox (`plugin_s3_gc_queue`), and post-restore cleanup (RFC 0001 v1.1 Sections 5.4 & 8.2).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgRow, Row};

use super::{
    is_pg_foreign_key_violation, validate_archive_sha256, validate_storage_generation,
    PgPluginRegistryStore, PluginPinKind,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginS3GcQueueEntry {
    pub project_id: String,
    pub archive_sha256: String,
    pub storage_generation: i64,
    pub s3_object_key: String,
    pub enqueued_at_ms: i64,
    pub last_attempt_ms: Option<i64>,
    pub attempt_count: i32,
}

/// Parameters controlling Stage 1 GC eligibility evaluation.
#[derive(Debug, Clone, Copy)]
pub struct StageGcOptions {
    pub now_ms: i64,
    /// Grace window before orphaned `'staging'` rows (no active task) may be tombstoned.
    pub staging_orphan_grace_ms: i64,
    /// Maximum rows staged in a single GC pass.
    pub limit: i64,
}

/// Result summary of `AgiStackRestore` post-restore PG cleanup (RFC 0001 Section 8.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RestoreCleanupSummary {
    pub cleared_replicas: u64,
    pub cleared_backup_pins: u64,
    pub failed_interrupted_tasks: u64,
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

fn map_gc_queue_row(row: &PgRow) -> PluginS3GcQueueEntry {
    PluginS3GcQueueEntry {
        project_id: row.get("project_id"),
        archive_sha256: row.get("archive_sha256"),
        storage_generation: row.get("storage_generation"),
        s3_object_key: row.get("s3_object_key"),
        enqueued_at_ms: row.get("enqueued_at_ms"),
        last_attempt_ms: row.get("last_attempt_ms"),
        attempt_count: row.get("attempt_count"),
    }
}

impl PgPluginRegistryStore {
    /// Acquire a strong-reference pin or project-wide `backup_snapshot` barrier.
    pub async fn acquire_pin(
        &self,
        input: &AcquirePinInput,
    ) -> CoreResult<PluginArtifactPinRecord> {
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

    /// Returns `true` when any unexpired `backup_snapshot` barrier is active for this project,
    /// freezing both Stage 1 tombstoning and Stage 2 physical S3 deletions.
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

    /// Stage 1 GC (RFC 0001 v1.1 Section 5.4):
    /// Atomically transitions eligible unreferenced `'active'` (past `gc_after_ms`) or stale
    /// `'staging'` (past `staging_orphan_grace_ms`) rows to `gc_state = 'deleting'` and enqueues
    /// their exact `(project_id, archive_sha256, storage_generation, s3_object_key)` into
    /// `plugin_s3_gc_queue`.
    ///
    /// Hard barriers checked inside the transaction:
    /// 1. Active `backup_snapshot` pin freezes the entire project pass (returns empty).
    /// 2. Any reference in `plugin_desired_packages.{current,previous}_archive_sha256` or
    ///    `plugin_artifact_pins` (also enforced unconditionally by composite `ON UPDATE RESTRICT`).
    /// 3. Any soft reference in pending/running `plugin_tasks`, live `plugin_replica_state`,
    ///    retained `session_document_bindings`, live `client_ui_leases`, or non-retired
    ///    `:policy:` `plugin_journal_state`.
    pub async fn stage_unreferenced_for_gc(
        &self,
        opts: StageGcOptions,
    ) -> CoreResult<Vec<PluginS3GcQueueEntry>> {
        if opts.limit <= 0 {
            return Ok(Vec::new());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg stage gc tx: {e}")))?;

        let backup_active: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM plugin_artifact_pins
                WHERE project_id = $1
                  AND pin_kind = 'backup_snapshot'
                  AND expires_at_ms > $2
             )",
        )
        .bind(&self.project_id)
        .bind(opts.now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg stage gc backup barrier check: {e}")))?;
        if backup_active {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg close backup-frozen gc tx: {e}")))?;
            return Ok(Vec::new());
        }

        let staging_cutoff = opts
            .now_ms
            .saturating_sub(opts.staging_orphan_grace_ms.max(0));
        let candidates = sqlx::query(
            "SELECT a.archive_sha256, a.storage_generation, a.s3_object_key
             FROM plugin_artifacts a
             WHERE a.project_id = $1
               AND (
                   (a.gc_state = 'active' AND a.gc_after_ms IS NOT NULL AND a.gc_after_ms <= $2)
                   OR (a.gc_state = 'staging' AND a.created_at_ms <= $3)
               )
               AND NOT EXISTS (
                   SELECT 1 FROM plugin_desired_packages p
                   WHERE p.project_id = a.project_id
                     AND (p.current_archive_sha256 = a.archive_sha256
                          OR p.previous_archive_sha256 = a.archive_sha256)
               )
               AND NOT EXISTS (
                   SELECT 1 FROM plugin_artifact_pins pin
                   WHERE pin.project_id = a.project_id
                     AND pin.archive_sha256 = a.archive_sha256
               )
               AND NOT EXISTS (
                   SELECT 1 FROM plugin_tasks t
                   WHERE t.project_id = a.project_id
                     AND t.status IN ('pending', 'running')
                     AND t.plugin_id = a.plugin_id
               )
               AND NOT EXISTS (
                   SELECT 1
                   FROM plugin_replica_state r,
                        jsonb_array_elements(
                            CASE WHEN jsonb_typeof(r.plugins_json) = 'array'
                                 THEN r.plugins_json
                                 ELSE '[]'::jsonb
                            END
                        ) AS elem
                   WHERE r.project_id = a.project_id
                     AND r.lease_expires_at_ms >= $2
                     AND (elem->>'dir_sha256' = a.dir_sha256
                          OR elem->>'archive_sha256' = a.archive_sha256)
               )
               AND NOT EXISTS (
                   SELECT 1 FROM session_document_bindings b
                   WHERE b.project_id = a.project_id
                     AND b.plugin_id = a.plugin_id
                     AND b.artifact = a.dir_sha256
               )
               AND NOT EXISTS (
                   SELECT 1 FROM client_ui_leases l
                   WHERE l.project_id = a.project_id
                     AND l.plugin_id = a.plugin_id
                     AND l.expires_at_ms >= $2
               )
               AND NOT EXISTS (
                   SELECT 1 FROM plugin_journal_state s
                   WHERE s.tenant = ''
                     AND s.owner = ''
                     AND s.body <> 'retired'
                     AND s.plugin_id LIKE ':policy:[%'
                     AND (substring(s.plugin_id FROM 9)::jsonb)->>0 = a.plugin_id
                     AND ((substring(s.plugin_id FROM 9)::jsonb)->>1 IS NULL
                          OR (substring(s.plugin_id FROM 9)::jsonb)->>1 = a.project_id)
                     AND (substring(s.plugin_id FROM 9)::jsonb)->>2 = a.dir_sha256
               )
             ORDER BY a.created_at_ms ASC, a.archive_sha256 ASC
             LIMIT $4
             FOR UPDATE OF a SKIP LOCKED",
        )
        .bind(&self.project_id)
        .bind(opts.now_ms)
        .bind(staging_cutoff)
        .bind(opts.limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg select gc candidates: {e}")))?;

        let mut queued = Vec::with_capacity(candidates.len());
        for cand in candidates {
            let archive_sha256: String = cand.get("archive_sha256");
            let storage_generation: i64 = cand.get("storage_generation");
            let s3_object_key: String = cand.get("s3_object_key");

            sqlx::query(
                "UPDATE plugin_artifacts
                 SET gc_state = 'deleting',
                     gc_deleting_since_ms = $3
                 WHERE project_id = $1 AND archive_sha256 = $2",
            )
            .bind(&self.project_id)
            .bind(&archive_sha256)
            .bind(opts.now_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg mark artifact deleting: {e}")))?;

            let qrow = sqlx::query(
                "INSERT INTO plugin_s3_gc_queue
                    (project_id, archive_sha256, storage_generation, s3_object_key, enqueued_at_ms)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (project_id, archive_sha256, storage_generation) DO UPDATE SET
                    s3_object_key = EXCLUDED.s3_object_key
                 RETURNING *",
            )
            .bind(&self.project_id)
            .bind(&archive_sha256)
            .bind(storage_generation)
            .bind(&s3_object_key)
            .bind(opts.now_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg enqueue s3 gc item: {e}")))?;
            queued.push(map_gc_queue_row(&qrow));
        }

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit stage gc: {e}")))?;
        Ok(queued)
    }

    /// List pending S3 deletions from `plugin_s3_gc_queue` (empty when backup barrier is active).
    pub async fn list_gc_queue(
        &self,
        now_ms: i64,
        limit: i64,
    ) -> CoreResult<Vec<PluginS3GcQueueEntry>> {
        if limit <= 0 || self.has_active_backup_barrier(now_ms).await? {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT * FROM plugin_s3_gc_queue
             WHERE project_id = $1
             ORDER BY enqueued_at_ms ASC, archive_sha256 ASC, storage_generation ASC
             LIMIT $2",
        )
        .bind(&self.project_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list s3 gc queue: {e}")))?;
        Ok(rows.iter().map(map_gc_queue_row).collect())
    }

    pub async fn record_gc_attempt(
        &self,
        archive_sha256: &str,
        storage_generation: i64,
        now_ms: i64,
    ) -> CoreResult<bool> {
        validate_archive_sha256(archive_sha256)?;
        validate_storage_generation(storage_generation)?;
        let done = sqlx::query(
            "UPDATE plugin_s3_gc_queue
             SET attempt_count = attempt_count + 1,
                 last_attempt_ms = $4
             WHERE project_id = $1 AND archive_sha256 = $2 AND storage_generation = $3",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(storage_generation)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg record s3 gc attempt: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Stage 3 GC (RFC 0001 v1.1 Section 5.4):
    /// Called strictly AFTER physical S3 `DeleteObject(.g<storage_generation>)` succeeded.
    /// Removes the outbox entry and transitions `plugin_artifacts` to `'deleted'` ONLY if it
    /// still sits at `(gc_state = 'deleting', storage_generation = $gen)` -- retaining the
    /// monotonic `storage_generation` watermark and leaving any newer `.g<gen+1>` row untouched.
    pub async fn confirm_s3_deleted(
        &self,
        archive_sha256: &str,
        storage_generation: i64,
    ) -> CoreResult<bool> {
        validate_archive_sha256(archive_sha256)?;
        validate_storage_generation(storage_generation)?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg confirm s3 deleted tx: {e}")))?;

        let removed = sqlx::query(
            "DELETE FROM plugin_s3_gc_queue
             WHERE project_id = $1 AND archive_sha256 = $2 AND storage_generation = $3",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(storage_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg delete s3 gc queue item: {e}")))?;

        sqlx::query(
            "UPDATE plugin_artifacts
             SET gc_state = 'deleted'
             WHERE project_id = $1
               AND archive_sha256 = $2
               AND storage_generation = $3
               AND gc_state = 'deleting'",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(storage_generation)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg finalize deleted tombstone: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit confirm s3 deleted: {e}")))?;
        Ok(removed.rows_affected() > 0)
    }

    /// Post-restore PG cleanup (`AgiStackRestore`, RFC 0001 Section 8.2):
    /// Purges stale `plugin_replica_state` rows and `backup_snapshot` pins, and transitions
    /// any interrupted `running` tasks to `failed` so ghost replicas/tasks cannot mislead UI.
    pub async fn cleanup_after_restore(
        &self,
        now_ms: i64,
        reason: &str,
    ) -> CoreResult<RestoreCleanupSummary> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg restore cleanup tx: {e}")))?;

        let cleared_replicas = sqlx::query(
            "DELETE FROM plugin_replica_state
             WHERE project_id = $1 AND profile_name = $2",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg clear restored replicas: {e}")))?
        .rows_affected();

        let cleared_backup_pins = sqlx::query(
            "DELETE FROM plugin_artifact_pins
             WHERE project_id = $1 AND pin_kind = 'backup_snapshot'",
        )
        .bind(&self.project_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg clear restored backup pins: {e}")))?
        .rows_affected();

        let failed_interrupted_tasks = sqlx::query(
            "UPDATE plugin_tasks
             SET status = 'failed',
                 error_message = $3,
                 finished_at_ms = $4,
                 lease_expires_at_ms = NULL
             WHERE project_id = $1 AND profile_name = $2 AND status = 'running'",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(reason)
        .bind(now_ms)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg fail interrupted restored tasks: {e}")))?
        .rows_affected();

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit restore cleanup: {e}")))?;

        Ok(RestoreCleanupSummary {
            cleared_replicas,
            cleared_backup_pins,
            failed_interrupted_tasks,
        })
    }
}
