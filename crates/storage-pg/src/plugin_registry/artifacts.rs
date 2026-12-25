//! Immutable content-addressed artifact catalog (`plugin_artifacts`) with
//! monotonic `storage_generation` pre-reservation and GC tombstone fencing
//! (RFC 0001 v1.1 Sections 5.3 & 5.4).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{postgres::PgRow, Postgres, Row, Transaction};

use super::{
    validate_archive_sha256, validate_storage_generation, PgPluginRegistryStore,
    PluginArtifactGcState, MAX_PLUGIN_ARCHIVE_BYTES,
};

/// Persisted row in `plugin_artifacts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginArtifactRecord {
    pub project_id: String,
    pub archive_sha256: String,
    pub storage_generation: i64,
    pub gc_state: PluginArtifactGcState,
    pub gc_deleting_since_ms: Option<i64>,
    pub dir_sha256: String,
    pub plugin_id: String,
    pub version: String,
    pub schema_version: String,
    pub runtime_kind: String,
    pub parallel: bool,
    pub signer_key_id: Option<String>,
    pub package_trust_json: Value,
    pub manifest_json: Value,
    pub s3_object_key: String,
    pub archive_bytes: i64,
    pub created_at_ms: i64,
    pub gc_after_ms: Option<i64>,
}

/// Verified `.agipkg` metadata supplied during TX0 generation pre-reservation.
#[derive(Debug, Clone)]
pub struct ReserveArtifactInput {
    pub archive_sha256: String,
    pub dir_sha256: String,
    pub plugin_id: String,
    pub version: String,
    pub schema_version: String,
    pub runtime_kind: String,
    pub parallel: bool,
    pub signer_key_id: Option<String>,
    pub package_trust_json: Value,
    pub manifest_json: Value,
    pub archive_bytes: i64,
    pub now_ms: i64,
}

/// Outcome of TX0 artifact generation pre-reservation before S3 upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveArtifactOutcome {
    /// Artifact is already `'active'` at `storage_generation` (`gc_after_ms` cleared);
    /// caller does not need to re-upload bytes to S3.
    AlreadyActive(PluginArtifactRecord),
    /// Caller must physically upload `.agipkg` bytes to `record.s3_object_key` at
    /// `record.storage_generation` using `If-None-Match: *` before activating.
    /// When `reallocated_from_tombstone` is `true`, the previous generation entered
    /// `'deleting'`/`'deleted'` and was queued in `plugin_s3_gc_queue`, so reusing
    /// any prior S3 generation is strictly forbidden.
    MustUpload {
        record: PluginArtifactRecord,
        reallocated_from_tombstone: bool,
    },
}

pub(crate) fn map_artifact_row(row: &PgRow) -> CoreResult<PluginArtifactRecord> {
    let gc_raw: String = row.get("gc_state");
    Ok(PluginArtifactRecord {
        project_id: row.get("project_id"),
        archive_sha256: row.get("archive_sha256"),
        storage_generation: row.get("storage_generation"),
        gc_state: PluginArtifactGcState::parse(&gc_raw)?,
        gc_deleting_since_ms: row.get("gc_deleting_since_ms"),
        dir_sha256: row.get("dir_sha256"),
        plugin_id: row.get("plugin_id"),
        version: row.get("version"),
        schema_version: row.get("schema_version"),
        runtime_kind: row.get("runtime_kind"),
        parallel: row.get("parallel"),
        signer_key_id: row.get("signer_key_id"),
        package_trust_json: row.get("package_trust_json"),
        manifest_json: row.get("manifest_json"),
        s3_object_key: row.get("s3_object_key"),
        archive_bytes: row.get("archive_bytes"),
        created_at_ms: row.get("created_at_ms"),
        gc_after_ms: row.get("gc_after_ms"),
    })
}

fn validate_reserve_input(input: &ReserveArtifactInput) -> CoreResult<()> {
    validate_archive_sha256(&input.archive_sha256)?;
    if input.dir_sha256.trim().is_empty()
        || input.plugin_id.trim().is_empty()
        || input.version.trim().is_empty()
        || input.schema_version.trim().is_empty()
        || input.runtime_kind.trim().is_empty()
    {
        return Err(CoreError::Plan(
            "plugin artifact metadata fields (dir_sha256, plugin_id, version, schema_version, runtime_kind) must be non-empty".into(),
        ));
    }
    if input.archive_bytes <= 0 || input.archive_bytes > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err(CoreError::Plan(format!(
            "plugin artifact archive_bytes ({}) must be in 1..={MAX_PLUGIN_ARCHIVE_BYTES}",
            input.archive_bytes
        )));
    }
    Ok(())
}

impl PgPluginRegistryStore {
    /// TX0 publisher pre-reservation (RFC 0001 v1.1 Section 5.4):
    /// - Missing row -> inserts `(gc_state='staging', storage_generation=1)`.
    /// - Existing `'active'` -> clears `gc_after_ms` and returns `AlreadyActive`.
    /// - Existing `'staging'` -> joins the same `storage_generation` (`MustUpload`).
    /// - Existing `'deleting'` or `'deleted'` -> ensures old `.g<G>` is recorded in
    ///   `plugin_s3_gc_queue` (for `'deleting'`), advances monotonically to
    ///   `(gc_state='staging', storage_generation = G + 1, s3_object_key = '.g<G+1>')`,
    ///   and requires physical upload of the new generation.
    pub async fn reserve_artifact_generation(
        &self,
        input: &ReserveArtifactInput,
    ) -> CoreResult<ReserveArtifactOutcome> {
        validate_reserve_input(input)?;
        let initial_key = self.object_key(&input.archive_sha256, 1)?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg reserve artifact tx: {e}")))?;

        let inserted = sqlx::query(
            "INSERT INTO plugin_artifacts (
                project_id, archive_sha256, storage_generation, gc_state, gc_deleting_since_ms,
                dir_sha256, plugin_id, version, schema_version, runtime_kind, parallel,
                signer_key_id, package_trust_json, manifest_json, s3_object_key,
                archive_bytes, created_at_ms, gc_after_ms
             ) VALUES (
                $1, $2, 1, 'staging', NULL,
                $3, $4, $5, $6, $7, $8,
                $9, $10, $11, $12,
                $13, $14, NULL
             )
             ON CONFLICT (project_id, archive_sha256) DO NOTHING
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(&input.archive_sha256)
        .bind(&input.dir_sha256)
        .bind(&input.plugin_id)
        .bind(&input.version)
        .bind(&input.schema_version)
        .bind(&input.runtime_kind)
        .bind(input.parallel)
        .bind(input.signer_key_id.as_deref())
        .bind(&input.package_trust_json)
        .bind(&input.manifest_json)
        .bind(&initial_key)
        .bind(input.archive_bytes)
        .bind(input.now_ms)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert staging plugin artifact: {e}")))?;

        if let Some(row) = inserted {
            let rec = map_artifact_row(&row)?;
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg commit reserve artifact: {e}")))?;
            return Ok(ReserveArtifactOutcome::MustUpload {
                record: rec,
                reallocated_from_tombstone: false,
            });
        }

        let locked = sqlx::query(
            "SELECT * FROM plugin_artifacts
             WHERE project_id = $1 AND archive_sha256 = $2
             FOR UPDATE",
        )
        .bind(&self.project_id)
        .bind(&input.archive_sha256)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg lock plugin artifact: {e}")))?;
        let existing = map_artifact_row(&locked)?;

        let outcome = match existing.gc_state {
            PluginArtifactGcState::Active => {
                let expected_key =
                    self.object_key(&input.archive_sha256, existing.storage_generation)?;
                if existing.dir_sha256 != input.dir_sha256
                    || existing.plugin_id != input.plugin_id
                    || existing.version != input.version
                    || existing.archive_bytes != input.archive_bytes
                    || existing.s3_object_key != expected_key
                {
                    return Err(CoreError::Storage(format!(
                        "immutable plugin artifact metadata or key-prefix mismatch for '{}'",
                        input.archive_sha256
                    )));
                }
                let updated = sqlx::query(
                    "UPDATE plugin_artifacts
                     SET gc_after_ms = NULL
                     WHERE project_id = $1 AND archive_sha256 = $2
                     RETURNING *",
                )
                .bind(&self.project_id)
                .bind(&input.archive_sha256)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg clear active gc_after_ms: {e}")))?;
                ReserveArtifactOutcome::AlreadyActive(map_artifact_row(&updated)?)
            }
            PluginArtifactGcState::Staging => {
                let expected_key =
                    self.object_key(&input.archive_sha256, existing.storage_generation)?;
                if existing.dir_sha256 != input.dir_sha256
                    || existing.plugin_id != input.plugin_id
                    || existing.version != input.version
                    || existing.archive_bytes != input.archive_bytes
                    || existing.s3_object_key != expected_key
                {
                    return Err(CoreError::Storage(format!(
                        "staging plugin artifact metadata or key-prefix mismatch for '{}'",
                        input.archive_sha256
                    )));
                }
                ReserveArtifactOutcome::MustUpload {
                    record: existing,
                    reallocated_from_tombstone: false,
                }
            }
            PluginArtifactGcState::Deleting | PluginArtifactGcState::Deleted => {
                if existing.gc_state == PluginArtifactGcState::Deleting {
                    sqlx::query(
                        "INSERT INTO plugin_s3_gc_queue
                            (project_id, archive_sha256, storage_generation, s3_object_key, enqueued_at_ms)
                         VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (project_id, archive_sha256, storage_generation) DO NOTHING",
                    )
                    .bind(&self.project_id)
                    .bind(&existing.archive_sha256)
                    .bind(existing.storage_generation)
                    .bind(&existing.s3_object_key)
                    .bind(input.now_ms)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| CoreError::Storage(format!("pg ensure old gen in gc queue: {e}")))?;
                }
                let next_gen = existing
                    .storage_generation
                    .checked_add(1)
                    .ok_or_else(|| CoreError::Storage("storage_generation overflow".into()))?;
                let next_key = self.object_key(&input.archive_sha256, next_gen)?;
                let bumped = sqlx::query(
                    "UPDATE plugin_artifacts
                     SET storage_generation = $3,
                         gc_state = 'staging',
                         gc_deleting_since_ms = NULL,
                         dir_sha256 = $4,
                         plugin_id = $5,
                         version = $6,
                         schema_version = $7,
                         runtime_kind = $8,
                         parallel = $9,
                         signer_key_id = $10,
                         package_trust_json = $11,
                         manifest_json = $12,
                         s3_object_key = $13,
                         archive_bytes = $14,
                         created_at_ms = $15,
                         gc_after_ms = NULL
                     WHERE project_id = $1 AND archive_sha256 = $2
                     RETURNING *",
                )
                .bind(&self.project_id)
                .bind(&input.archive_sha256)
                .bind(next_gen)
                .bind(&input.dir_sha256)
                .bind(&input.plugin_id)
                .bind(&input.version)
                .bind(&input.schema_version)
                .bind(&input.runtime_kind)
                .bind(input.parallel)
                .bind(input.signer_key_id.as_deref())
                .bind(&input.package_trust_json)
                .bind(&input.manifest_json)
                .bind(&next_key)
                .bind(input.archive_bytes)
                .bind(input.now_ms)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("pg bump tombstone generation: {e}")))?;
                ReserveArtifactOutcome::MustUpload {
                    record: map_artifact_row(&bumped)?,
                    reallocated_from_tombstone: true,
                }
            }
        };

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit reserve artifact: {e}")))?;
        Ok(outcome)
    }

    /// Atomically activate a previously reserved artifact at `expected_generation` within an
    /// existing transaction. Returns `Ok(None)` if preempted by GC or a newer generation.
    pub(crate) async fn activate_artifact_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        archive_sha256: &str,
        expected_generation: i64,
    ) -> CoreResult<Option<PluginArtifactRecord>> {
        validate_archive_sha256(archive_sha256)?;
        validate_storage_generation(expected_generation)?;
        let row = sqlx::query(
            "UPDATE plugin_artifacts
             SET gc_state = 'active',
                 gc_after_ms = NULL,
                 gc_deleting_since_ms = NULL
             WHERE project_id = $1
               AND archive_sha256 = $2
               AND storage_generation = $3
               AND gc_state IN ('staging', 'active')
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(expected_generation)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg activate plugin artifact: {e}")))?;
        row.as_ref().map(map_artifact_row).transpose()
    }

    /// Standalone atomic activation CAS for an artifact whose S3 object upload succeeded.
    pub async fn activate_artifact(
        &self,
        archive_sha256: &str,
        expected_generation: i64,
    ) -> CoreResult<Option<PluginArtifactRecord>> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg activate artifact tx: {e}")))?;
        let res = self
            .activate_artifact_in_tx(&mut tx, archive_sha256, expected_generation)
            .await?;
        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit activate artifact: {e}")))?;
        Ok(res)
    }

    pub async fn get_artifact(
        &self,
        archive_sha256: &str,
    ) -> CoreResult<Option<PluginArtifactRecord>> {
        validate_archive_sha256(archive_sha256)?;
        let row = sqlx::query(
            "SELECT * FROM plugin_artifacts
             WHERE project_id = $1 AND archive_sha256 = $2",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get plugin artifact: {e}")))?;
        row.as_ref().map(map_artifact_row).transpose()
    }

    pub async fn list_artifacts(
        &self,
        gc_state: Option<PluginArtifactGcState>,
    ) -> CoreResult<Vec<PluginArtifactRecord>> {
        let rows = match gc_state {
            Some(state) => {
                sqlx::query(
                    "SELECT * FROM plugin_artifacts
                     WHERE project_id = $1 AND gc_state = $2
                     ORDER BY created_at_ms DESC, archive_sha256 ASC",
                )
                .bind(&self.project_id)
                .bind(state.as_str())
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sqlx::query(
                    "SELECT * FROM plugin_artifacts
                     WHERE project_id = $1
                     ORDER BY created_at_ms DESC, archive_sha256 ASC",
                )
                .bind(&self.project_id)
                .fetch_all(&self.pool)
                .await
            }
        }
        .map_err(|e| CoreError::Storage(format!("pg list plugin artifacts: {e}")))?;
        rows.iter().map(map_artifact_row).collect()
    }

    /// Set a grace-period eligibility timestamp (`gc_after_ms`) on an `'active'` artifact.
    pub async fn mark_gc_after(&self, archive_sha256: &str, gc_after_ms: i64) -> CoreResult<bool> {
        validate_archive_sha256(archive_sha256)?;
        let done = sqlx::query(
            "UPDATE plugin_artifacts
             SET gc_after_ms = $3
             WHERE project_id = $1 AND archive_sha256 = $2 AND gc_state = 'active'",
        )
        .bind(&self.project_id)
        .bind(archive_sha256)
        .bind(gc_after_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg mark plugin artifact gc_after_ms: {e}")))?;
        Ok(done.rows_affected() > 0)
    }
}

/// Outcome of locking & validating `plugin_artifacts` rows before admitting a durable
/// retention reference (session document binding, UI lease pin, or journal policy).
#[derive(Debug)]
pub(crate) enum ArtifactAdmissionError {
    NotActive { plugin_id: String, artifact: String },
    Storage(sqlx::Error),
}

/// Lock matching `plugin_artifacts` rows `FOR SHARE` in canonical ascending `archive_sha256`
/// order before committing a retention reference (`session_document_bindings`, `client_ui_leases`,
/// or `plugin_journal_state`).
///
/// - Expand-only safe: returns `Ok(())` when `plugin_artifacts` has not yet been migrated.
/// - Standalone-test safe: returns `Ok(())` when no `plugin_artifacts` row tracks `(project_id,
///   plugin_id, artifact)`.
/// - When one or more `plugin_artifacts` rows match `(project_id, plugin_id, artifact)`, requires
///   at least one matched row to be `'active'`; otherwise rejects admission so a retained
///   reference can never bind to a `'deleting'`, `'deleted'`, or `'staging'` artifact.
/// - Holding `FOR SHARE` until commit serializes with `stage_unreferenced_for_gc`'s
///   `FOR UPDATE OF a SKIP LOCKED` + post-lock fresh-snapshot re-verification.
pub(crate) async fn lock_active_artifacts_for_admission(
    tx: &mut Transaction<'_, Postgres>,
    project_id: &str,
    refs: &[(&str, &str)],
) -> Result<(), ArtifactAdmissionError> {
    let unique: std::collections::BTreeSet<(&str, &str)> = refs
        .iter()
        .copied()
        .filter(|(plugin, artifact)| !plugin.is_empty() && !artifact.is_empty())
        .collect();
    if unique.is_empty() {
        return Ok(());
    }

    let table_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('plugin_artifacts') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await
            .map_err(ArtifactAdmissionError::Storage)?;
    if !table_exists {
        return Ok(());
    }

    let plugin_ids: Vec<&str> = unique.iter().map(|(p, _)| *p).collect();
    let artifacts: Vec<&str> = unique.iter().map(|(_, a)| *a).collect();
    let rows = sqlx::query(
        "SELECT plugin_id, dir_sha256, archive_sha256, gc_state
         FROM plugin_artifacts
         WHERE project_id = $1
           AND EXISTS (
               SELECT 1
               FROM UNNEST($2::text[], $3::text[]) AS req(plugin_id, artifact)
               WHERE req.plugin_id = plugin_artifacts.plugin_id
                 AND (plugin_artifacts.dir_sha256 = req.artifact
                      OR plugin_artifacts.archive_sha256 = req.artifact)
           )
         ORDER BY archive_sha256 ASC
         FOR SHARE",
    )
    .bind(project_id)
    .bind(&plugin_ids)
    .bind(&artifacts)
    .fetch_all(&mut **tx)
    .await
    .map_err(ArtifactAdmissionError::Storage)?;

    for (req_plugin, req_artifact) in unique {
        let mut matched_any = false;
        let mut matched_active = false;
        for row in &rows {
            let plugin_id: &str = row.get("plugin_id");
            let dir_sha256: &str = row.get("dir_sha256");
            let archive_sha256: &str = row.get("archive_sha256");
            if plugin_id == req_plugin
                && (dir_sha256 == req_artifact || archive_sha256 == req_artifact)
            {
                matched_any = true;
                let gc_state: &str = row.get("gc_state");
                if gc_state == "active" {
                    matched_active = true;
                    break;
                }
            }
        }
        if matched_any && !matched_active {
            return Err(ArtifactAdmissionError::NotActive {
                plugin_id: req_plugin.to_string(),
                artifact: req_artifact.to_string(),
            });
        }
    }
    Ok(())
}
