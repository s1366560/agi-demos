//! PostgreSQL-backed [`ProjectionCheckpointPort`] supporting both tenant-scoped
//! and dynamic multi-tenant resolution via `projection_checkpoints`.

use agistack_core::agent::projections::ProjectionCheckpoint;
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort};
use async_trait::async_trait;
use sqlx::{PgPool, Row};

use crate::session_store_leases::acquire_advisory_lock;
use crate::sql_util::{advisory_lock_key, normalize_project, normalize_tenant, now_epoch_ms};

pub(crate) const MULTI_TENANT_SAVE_CHECKPOINT_SQL: &str = "INSERT INTO projection_checkpoints (
        tenant_id, project_id, session_id, schema_version, next_seq, checkpoint_json, updated_at_ms
    )
    SELECT h.tenant_id, $1, $2, $3, $4, $5, $6
    FROM session_headers h
    WHERE h.project_id = $1 AND h.session_id = $2
      AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2)=1
    ON CONFLICT (tenant_id, project_id, session_id) DO UPDATE SET
        schema_version = EXCLUDED.schema_version,
        next_seq = EXCLUDED.next_seq,
        checkpoint_json = EXCLUDED.checkpoint_json,
        updated_at_ms = EXCLUDED.updated_at_ms
    WHERE projection_checkpoints.next_seq <= EXCLUDED.next_seq
       OR projection_checkpoints.schema_version < EXCLUDED.schema_version";

pub(crate) const MULTI_TENANT_LOAD_CHECKPOINT_SQL: &str = "SELECT c.checkpoint_json
    FROM projection_checkpoints c
    INNER JOIN session_headers h
      ON h.tenant_id = c.tenant_id
     AND h.project_id = c.project_id
     AND h.session_id = c.session_id
    WHERE h.project_id = $1 AND h.session_id = $2
      AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2)=1";

pub(crate) const FENCED_SAVE_CHECKPOINT_SQL: &str = "INSERT INTO projection_checkpoints (
        tenant_id, project_id, session_id, schema_version, next_seq, checkpoint_json, updated_at_ms
    )
    SELECT h.tenant_id, $1, $2, $3, $4, $5, $6
    FROM session_headers h
    WHERE h.project_id = $1 AND h.session_id = $2
      AND ($7::text IS NULL OR h.tenant_id = $7)
      AND ($8::bigint IS NULL OR h.lease_epoch = $8)
      AND (SELECT COUNT(*) FROM session_headers WHERE project_id=$1 AND session_id=$2 AND ($7::text IS NULL OR tenant_id = $7)) = 1
    ON CONFLICT (tenant_id, project_id, session_id) DO UPDATE SET
        schema_version = EXCLUDED.schema_version,
        next_seq = EXCLUDED.next_seq,
        checkpoint_json = EXCLUDED.checkpoint_json,
        updated_at_ms = EXCLUDED.updated_at_ms
    WHERE projection_checkpoints.next_seq <= EXCLUDED.next_seq
       OR projection_checkpoints.schema_version < EXCLUDED.schema_version";

#[derive(Clone)]
pub struct PgProjectionCheckpointStore {
    pool: PgPool,
    tenant_scope: Option<String>,
    project_id: String,
}

impl PgProjectionCheckpointStore {
    /// Construct a checkpoint store scoped to a fixed `(tenant_id, project_id)`.
    pub fn new(pool: PgPool, tenant_id: impl Into<String>, project_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_scope: Some(normalize_tenant(&tenant_id.into())),
            project_id: normalize_project(&project_id.into()),
        }
    }

    /// Construct a multi-tenant checkpoint store that dynamically resolves each
    /// session's owning `tenant_id` from `session_headers` within `project_id`.
    pub fn multi_tenant(pool: PgPool, project_id: impl Into<String>) -> Self {
        Self {
            pool,
            tenant_scope: None,
            project_id: normalize_project(&project_id.into()),
        }
    }

    pub fn tenant_scope(&self) -> Option<&str> {
        self.tenant_scope.as_deref()
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Persist a projection checkpoint fenced by `expected_lease_epoch` against
    /// `session_headers.lease_epoch`. Returns `Ok(true)` when the checkpoint row
    /// was inserted/updated, or `Ok(false)` if the session was deleted or fenced
    /// out by a newer `lease_epoch` or higher `next_seq`.
    pub async fn save_projection_checkpoint_fenced(
        &self,
        checkpoint: &ProjectionCheckpoint,
        expected_lease_epoch: Option<u64>,
    ) -> CoreResult<bool> {
        if checkpoint.session_id.trim().is_empty() {
            return Err(CoreError::Checkpoint(
                "projection checkpoint session_id cannot be empty".into(),
            ));
        }
        let schema_version = i32::try_from(checkpoint.schema_version).unwrap_or(i32::MAX);
        let next_seq = i64::try_from(checkpoint.next_seq()).unwrap_or(i64::MAX);
        let checkpoint_json = serde_json::to_value(checkpoint)
            .map_err(|e| CoreError::Checkpoint(format!("serialize projection checkpoint: {e}")))?;
        let now_ms = now_epoch_ms();
        let fenced_epoch = expected_lease_epoch.map(|e| i64::try_from(e).unwrap_or(i64::MAX));

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg fenced checkpoint tx begin: {e}")))?;
        acquire_advisory_lock(
            &mut tx,
            advisory_lock_key(&self.project_id, &checkpoint.session_id),
        )
        .await?;

        let done = sqlx::query(FENCED_SAVE_CHECKPOINT_SQL)
            .bind(&self.project_id)
            .bind(&checkpoint.session_id)
            .bind(schema_version)
            .bind(next_seq)
            .bind(checkpoint_json)
            .bind(now_ms)
            .bind(self.tenant_scope.as_deref())
            .bind(fenced_epoch)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                CoreError::Storage(format!("save fenced pg projection checkpoint: {e}"))
            })?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg fenced checkpoint tx commit: {e}")))?;
        Ok(done.rows_affected() > 0)
    }
}

#[async_trait]
impl ProjectionCheckpointPort for PgProjectionCheckpointStore {
    async fn save_projection_checkpoint(
        &self,
        checkpoint: &ProjectionCheckpoint,
    ) -> CoreResult<()> {
        if checkpoint.session_id.trim().is_empty() {
            return Err(CoreError::Checkpoint(
                "projection checkpoint session_id cannot be empty".into(),
            ));
        }
        let schema_version = i32::try_from(checkpoint.schema_version).unwrap_or(i32::MAX);
        let next_seq = i64::try_from(checkpoint.next_seq()).unwrap_or(i64::MAX);
        let checkpoint_json = serde_json::to_value(checkpoint)
            .map_err(|e| CoreError::Checkpoint(format!("serialize projection checkpoint: {e}")))?;
        let now_ms = now_epoch_ms();

        if let Some(ref tenant_id) = self.tenant_scope {
            sqlx::query(
                "INSERT INTO projection_checkpoints
                    (tenant_id, project_id, session_id, schema_version, next_seq, checkpoint_json, updated_at_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (tenant_id, project_id, session_id) DO UPDATE SET
                    schema_version = EXCLUDED.schema_version,
                    next_seq = EXCLUDED.next_seq,
                    checkpoint_json = EXCLUDED.checkpoint_json,
                    updated_at_ms = EXCLUDED.updated_at_ms
                 WHERE projection_checkpoints.next_seq <= EXCLUDED.next_seq
                    OR projection_checkpoints.schema_version < EXCLUDED.schema_version",
            )
            .bind(tenant_id)
            .bind(&self.project_id)
            .bind(&checkpoint.session_id)
            .bind(schema_version)
            .bind(next_seq)
            .bind(checkpoint_json)
            .bind(now_ms)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("save pg projection checkpoint: {e}")))?;
        } else {
            // Take the same per-(project_id, session_id) advisory transaction lock as
            // `delete_session_tx` so concurrent deletion cannot race with checkpoint persistence,
            // and bind tenant_id atomically from the live `session_headers` row (atomic no-op if
            // deleted — never fabricate a ghost `'default'` row).
            let mut tx = self
                .pool
                .begin()
                .await
                .map_err(|e| CoreError::Storage(format!("pg checkpoint tx begin: {e}")))?;
            acquire_advisory_lock(
                &mut tx,
                advisory_lock_key(&self.project_id, &checkpoint.session_id),
            )
            .await?;

            sqlx::query(MULTI_TENANT_SAVE_CHECKPOINT_SQL)
                .bind(&self.project_id)
                .bind(&checkpoint.session_id)
                .bind(schema_version)
                .bind(next_seq)
                .bind(checkpoint_json)
                .bind(now_ms)
                .execute(&mut *tx)
                .await
                .map_err(|e| CoreError::Storage(format!("save pg projection checkpoint: {e}")))?;

            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg checkpoint tx commit: {e}")))?;
        }
        Ok(())
    }

    async fn load_projection_checkpoint(
        &self,
        session_id: &str,
    ) -> CoreResult<Option<ProjectionCheckpoint>> {
        if session_id.trim().is_empty() {
            return Ok(None);
        }
        let row = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "SELECT checkpoint_json FROM projection_checkpoints
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
            )
            .bind(scope)
            .bind(&self.project_id)
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await
        } else {
            sqlx::query(MULTI_TENANT_LOAD_CHECKPOINT_SQL)
                .bind(&self.project_id)
                .bind(session_id)
                .fetch_optional(&self.pool)
                .await
        }
        .map_err(|e| CoreError::Storage(format!("load pg projection checkpoint: {e}")))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let val: serde_json::Value = row.get("checkpoint_json");
        let loaded: ProjectionCheckpoint = serde_json::from_value(val).map_err(|e| {
            CoreError::Checkpoint(format!("corrupt projection checkpoint json: {e}"))
        })?;
        if loaded.session_id != session_id {
            return Err(CoreError::Checkpoint(format!(
                "projection checkpoint session_id mismatch: expected '{}', got '{}'",
                session_id, loaded.session_id
            )));
        }
        Ok(Some(loaded))
    }

    async fn delete_projection_checkpoint(&self, session_id: &str) -> CoreResult<()> {
        if session_id.trim().is_empty() {
            return Ok(());
        }
        let res = if let Some(ref scope) = self.tenant_scope {
            sqlx::query(
                "DELETE FROM projection_checkpoints
                 WHERE tenant_id = $1 AND project_id = $2 AND session_id = $3",
            )
            .bind(scope)
            .bind(&self.project_id)
            .bind(session_id)
            .execute(&self.pool)
            .await
        } else {
            sqlx::query(
                "DELETE FROM projection_checkpoints
                 WHERE project_id = $1 AND session_id = $2
                   AND tenant_id IN (
                       SELECT MIN(tenant_id) FROM session_headers
                       WHERE project_id=$1 AND session_id=$2 HAVING COUNT(*)=1
                   )",
            )
            .bind(&self.project_id)
            .bind(session_id)
            .execute(&self.pool)
            .await
        };
        res.map_err(|e| CoreError::Storage(format!("delete pg projection checkpoint: {e}")))?;
        Ok(())
    }
}
