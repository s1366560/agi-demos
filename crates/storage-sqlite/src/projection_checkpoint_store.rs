//! SQLite-backed `ProjectionCheckpointPort` using WAL readers and `spawn_blocking`.

use std::sync::{Arc, Mutex};

use agistack_core::agent::projections::ProjectionCheckpoint;
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use crate::pool::SqliteDb;
use crate::sql_util::unix_epoch_ms;

#[derive(Clone)]
pub struct SqliteProjectionCheckpointStore {
    db: SqliteDb,
}

impl SqliteProjectionCheckpointStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            db: SqliteDb::from_writer(conn),
        }
    }

    pub(crate) fn from_db(db: SqliteDb) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ProjectionCheckpointPort for SqliteProjectionCheckpointStore {
    async fn save_projection_checkpoint(
        &self,
        checkpoint: &ProjectionCheckpoint,
    ) -> CoreResult<()> {
        if checkpoint.session_id.trim().is_empty() {
            return Err(CoreError::Checkpoint(
                "projection checkpoint session_id cannot be empty".into(),
            ));
        }
        let session_id = checkpoint.session_id.clone();
        let schema_version = i64::from(checkpoint.schema_version);
        let next_seq = i64::try_from(checkpoint.next_seq()).unwrap_or(i64::MAX);
        let checkpoint_json = serde_json::to_string(checkpoint)
            .map_err(|e| CoreError::Checkpoint(format!("serialize projection checkpoint: {e}")))?;
        let now_ms = unix_epoch_ms();
        self.db
            .write_async(move |conn| {
                conn.execute(
                    "INSERT INTO projection_checkpoints
                        (session_id, schema_version, next_seq, checkpoint_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(session_id) DO UPDATE SET
                       schema_version = excluded.schema_version,
                       next_seq = excluded.next_seq,
                       checkpoint_json = excluded.checkpoint_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        session_id,
                        schema_version,
                        next_seq,
                        checkpoint_json,
                        now_ms
                    ],
                )
                .map_err(|e| CoreError::Storage(format!("save projection checkpoint: {e}")))?;
                Ok(())
            })
            .await
    }

    async fn load_projection_checkpoint(
        &self,
        session_id: &str,
    ) -> CoreResult<Option<ProjectionCheckpoint>> {
        let session_id = session_id.to_string();
        self.db
            .read_async(move |conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT checkpoint_json FROM projection_checkpoints WHERE session_id = ?1",
                        params![&session_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Storage(format!("load projection checkpoint: {e}")))?;
                let Some(json) = raw else {
                    return Ok(None);
                };
                let loaded: ProjectionCheckpoint = serde_json::from_str(&json).map_err(|e| {
                    CoreError::Checkpoint(format!("corrupt projection checkpoint json: {e}"))
                })?;
                if loaded.session_id != session_id {
                    return Err(CoreError::Checkpoint(format!(
                        "projection checkpoint session_id mismatch: expected '{}', got '{}'",
                        session_id, loaded.session_id
                    )));
                }
                Ok(Some(loaded))
            })
            .await
    }

    async fn delete_projection_checkpoint(&self, session_id: &str) -> CoreResult<()> {
        let session_id = session_id.to_string();
        self.db
            .write_async(move |conn| {
                conn.execute(
                    "DELETE FROM projection_checkpoints WHERE session_id = ?1",
                    params![session_id],
                )
                .map_err(|e| CoreError::Storage(format!("delete projection checkpoint: {e}")))?;
                Ok(())
            })
            .await
    }
}
