//! Three-stage tombstone GC outbox (`plugin_s3_gc_queue`), leased Stage 2 deletion claims,
//! artifact-first Stage 3 deletion confirmation, and post-restore cleanup
//! (RFC 0001 v1.1 Sections 5.4 & 8.2).
//!
//! Deadlock-free total lock order across all plugin artifact & GC transactions:
//! `gc_barrier_xact_lock(project_id)` -> `plugin_artifacts` -> `plugin_s3_gc_queue`.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgRow, Row};

pub use super::pins::{AcquirePinInput, BackupBarrierStatus, PluginArtifactPinRecord};
use super::{validate_archive_sha256, validate_storage_generation, PgPluginRegistryStore};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginS3GcQueueEntry {
    pub project_id: String,
    pub archive_sha256: String,
    pub storage_generation: i64,
    pub s3_object_key: String,
    pub enqueued_at_ms: i64,
    pub last_attempt_ms: Option<i64>,
    pub attempt_count: i32,
    pub lease_owner: Option<String>,
    pub lease_expires_at_ms: Option<i64>,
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

fn map_gc_queue_row(row: &PgRow) -> PluginS3GcQueueEntry {
    PluginS3GcQueueEntry {
        project_id: row.get("project_id"),
        archive_sha256: row.get("archive_sha256"),
        storage_generation: row.get("storage_generation"),
        s3_object_key: row.get("s3_object_key"),
        enqueued_at_ms: row.get("enqueued_at_ms"),
        last_attempt_ms: row.get("last_attempt_ms"),
        attempt_count: row.get("attempt_count"),
        lease_owner: row.get("lease_owner"),
        lease_expires_at_ms: row.get("lease_expires_at_ms"),
    }
}

const UNREFERENCED_ARTIFACT_PREDICATES: &str = "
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
                     AND l.expires_at_ms >= $2
                     AND (
                         jsonb_typeof(l.payload_json) IS DISTINCT FROM 'object'
                         OR jsonb_typeof(l.payload_json->'pins') IS DISTINCT FROM 'object'
                         OR (
                             (l.payload_json->'pins')->a.plugin_id IS NOT NULL
                             AND (
                                 jsonb_typeof((l.payload_json->'pins')->a.plugin_id) IS DISTINCT FROM 'object'
                                 OR jsonb_typeof(((l.payload_json->'pins')->a.plugin_id)->'artifact') IS DISTINCT FROM 'string'
                                 OR ((l.payload_json->'pins')->a.plugin_id)->>'artifact' = ''
                                 OR ((l.payload_json->'pins')->a.plugin_id)->>'artifact' = a.dir_sha256
                                 OR ((l.payload_json->'pins')->a.plugin_id)->>'artifact' = a.archive_sha256
                             )
                         )
                     )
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
               )";

impl PgPluginRegistryStore {
    /// Stage 1 GC (RFC 0001 v1.1 Section 5.4):
    /// Serialized against `acquire_backup_barrier` via per-project advisory lock
    /// (`gc_barrier_xact_lock -> plugin_artifacts -> plugin_s3_gc_queue`) and against
    /// concurrent retention admissions (`session_document_bindings`, `client_ui_leases`,
    /// `plugin_journal_state`) via `FOR UPDATE OF a SKIP LOCKED` followed by a fresh-snapshot
    /// post-lock re-verification inside `READ COMMITTED`.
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
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.gc_barrier_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock gc barrier for stage 1: {e}")))?;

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
        let select_candidates_sql = format!(
            "SELECT a.archive_sha256, a.storage_generation, a.s3_object_key
             FROM plugin_artifacts a
             WHERE a.project_id = $1
               {UNREFERENCED_ARTIFACT_PREDICATES}
             ORDER BY a.created_at_ms ASC, a.archive_sha256 ASC
             LIMIT $4
             FOR UPDATE OF a SKIP LOCKED"
        );
        let candidates = sqlx::query(&select_candidates_sql)
            .bind(&self.project_id)
            .bind(opts.now_ms)
            .bind(staging_cutoff)
            .bind(opts.limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg select gc candidates: {e}")))?;

        let recheck_sql = format!(
            "SELECT EXISTS (
                SELECT 1
                FROM plugin_artifacts a
                WHERE a.project_id = $1
                  AND a.archive_sha256 = $4
                  {UNREFERENCED_ARTIFACT_PREDICATES}
             )"
        );

        let mut queued = Vec::with_capacity(candidates.len());
        for cand in candidates {
            let archive_sha256: String = cand.get("archive_sha256");
            let storage_generation: i64 = cand.get("storage_generation");
            let s3_object_key: String = cand.get("s3_object_key");

            // Separate statement strictly after acquiring `FOR UPDATE` on `a`: in PostgreSQL
            // `READ COMMITTED`, this takes a fresh snapshot that observes every concurrent
            // admission (`FOR SHARE` on `a`) that committed before `FOR UPDATE` succeeded.
            let still_unreferenced: bool = sqlx::query_scalar(&recheck_sql)
                .bind(&self.project_id)
                .bind(opts.now_ms)
                .bind(staging_cutoff)
                .bind(&archive_sha256)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg recheck gc candidate: {e}")))?;
            if !still_unreferenced {
                continue;
            }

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

    /// Stage 2 GC lease claim: atomically claims eligible `plugin_s3_gc_queue` entries under
    /// `gc_barrier_xact_lock`, returning empty whenever a `backup_snapshot` barrier is active.
    ///
    /// S3 deletion workers MUST claim via this method (never delete from read-only `list_gc_queue`)
    /// so `acquire_backup_barrier` can observe and drain every in-flight S3 deletion cleanly.
    pub async fn claim_gc_queue_batch(
        &self,
        worker_id: &str,
        lease_ttl_ms: i64,
        now_ms: i64,
        limit: i64,
    ) -> CoreResult<Vec<PluginS3GcQueueEntry>> {
        if worker_id.trim().is_empty() || lease_ttl_ms <= 0 || limit <= 0 {
            return Err(CoreError::Plan(
                "claim_gc_queue_batch requires non-empty worker_id and positive lease_ttl_ms/limit"
                    .into(),
            ));
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg claim gc batch tx: {e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.gc_barrier_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock gc barrier for stage 2: {e}")))?;

        let backup_active: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM plugin_artifact_pins
                WHERE project_id = $1
                  AND pin_kind = 'backup_snapshot'
                  AND expires_at_ms > $2
             )",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg claim gc backup barrier check: {e}")))?;
        if backup_active {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg close backup-frozen claim tx: {e}")))?;
            return Ok(Vec::new());
        }

        let lease_expires_at_ms = now_ms.saturating_add(lease_ttl_ms);
        let rows = sqlx::query(
            "WITH claimed AS (
                SELECT project_id, archive_sha256, storage_generation
                FROM plugin_s3_gc_queue
                WHERE project_id = $1
                  AND (lease_expires_at_ms IS NULL OR lease_expires_at_ms <= $2)
                ORDER BY enqueued_at_ms ASC, archive_sha256 ASC, storage_generation ASC
                LIMIT $3
                FOR UPDATE SKIP LOCKED
             )
             UPDATE plugin_s3_gc_queue q
             SET lease_owner = $4,
                 lease_expires_at_ms = $5,
                 last_attempt_ms = $2,
                 attempt_count = q.attempt_count + 1
             FROM claimed c
             WHERE q.project_id = c.project_id
               AND q.archive_sha256 = c.archive_sha256
               AND q.storage_generation = c.storage_generation
             RETURNING q.*",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .bind(limit)
        .bind(worker_id.trim())
        .bind(lease_expires_at_ms)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg claim s3 gc queue batch: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit claim gc batch: {e}")))?;
        Ok(rows.iter().map(map_gc_queue_row).collect())
    }

    /// Release an active Stage 2 GC deletion lease early when an S3 delete attempt fails
    /// without removing the object, allowing pending backup barriers to drain immediately.
    pub async fn release_gc_lease(
        &self,
        archive_sha256: &str,
        storage_generation: i64,
        worker_id: &str,
    ) -> CoreResult<bool> {
        validate_archive_sha256(archive_sha256)?;
        validate_storage_generation(storage_generation)?;
        let done = sqlx::query(
            "UPDATE plugin_s3_gc_queue
             SET lease_owner = NULL,
                 lease_expires_at_ms = NULL
             WHERE project_id = $1
               AND archive_sha256 = $2
               AND storage_generation = $3
               AND lease_owner = $4",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(storage_generation)
        .bind(worker_id.trim())
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg release s3 gc lease: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Read-only inspection of pending `plugin_s3_gc_queue` entries (empty when a backup
    /// barrier is active). For S3 deletion workers, use [`Self::claim_gc_queue_batch`].
    pub async fn list_gc_queue(
        &self,
        now_ms: i64,
        limit: i64,
    ) -> CoreResult<Vec<PluginS3GcQueueEntry>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg list gc queue tx: {e}")))?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.gc_barrier_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock gc barrier for list: {e}")))?;

        let backup_active: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM plugin_artifact_pins
                WHERE project_id = $1
                  AND pin_kind = 'backup_snapshot'
                  AND expires_at_ms > $2
             )",
        )
        .bind(&self.project_id)
        .bind(now_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list gc backup check: {e}")))?;
        if backup_active {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg close backup-frozen list tx: {e}")))?;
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
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list s3 gc queue: {e}")))?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit list gc queue: {e}")))?;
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
    /// Locks `plugin_artifacts` BEFORE deleting `plugin_s3_gc_queue` (matching
    /// `reserve_artifact_generation` and `stage_unreferenced_for_gc` lock order to avoid
    /// deadlocks during concurrent re-uploads), transitions matching `(deleting, gen)` to
    /// `'deleted'` while preserving the monotonic `storage_generation` watermark, and removes
    /// the outbox row.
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

        // Lock artifact row FIRST to maintain strict `plugin_artifacts -> plugin_s3_gc_queue`
        // lock order with `reserve_artifact_generation`.
        let artifact_row: Option<(i64, String)> = sqlx::query_as(
            "SELECT storage_generation, gc_state
             FROM plugin_artifacts
             WHERE project_id = $1 AND archive_sha256 = $2
             FOR UPDATE",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lock artifact for confirm delete: {e}")))?;

        if let Some((cur_gen, cur_state)) = artifact_row {
            if cur_gen == storage_generation && cur_state == "deleting" {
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
            }
        }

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

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit confirm s3 deleted: {e}")))?;
        Ok(removed.rows_affected() > 0)
    }

    /// Post-restore PG cleanup (`AgiStackRestore`, RFC 0001 Section 8.2):
    /// Purges stale `plugin_replica_state` rows and `backup_snapshot` pins, clears stale GC
    /// worker leases, and transitions any interrupted `running` tasks to `failed`.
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
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.gc_barrier_lock_key())
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg lock gc barrier for restore: {e}")))?;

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

        sqlx::query(
            "UPDATE plugin_s3_gc_queue
             SET lease_owner = NULL,
                 lease_expires_at_ms = NULL
             WHERE project_id = $1",
        )
        .bind(&self.project_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg clear restored gc leases: {e}")))?;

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
