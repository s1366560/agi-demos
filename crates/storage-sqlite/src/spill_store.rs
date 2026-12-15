//! SQLite-backed `SpillStorePort` for desktop/local single-file deployments.

use std::sync::{Arc, Mutex};

use agistack_core::agent::spill::SpillStorePort;
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use crate::pool::SqliteDb;
use crate::sql_util::unix_epoch_ms;

#[derive(Clone)]
pub struct SqliteSpillStore {
    db: SqliteDb,
}

impl SqliteSpillStore {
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
impl SpillStorePort for SqliteSpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        let session_id = session_id.to_string();
        let spill_id = spill_id.to_string();
        let content = content.to_string();
        let now_ms = unix_epoch_ms();
        self.db
            .write_async(move |conn| {
                conn.execute(
                    "INSERT INTO spill_blobs (session_id, spill_id, content, byte_len, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(session_id, spill_id) DO UPDATE SET
                       content = excluded.content,
                       byte_len = excluded.byte_len",
                    params![session_id, spill_id, content, content.len() as i64, now_ms],
                )
                .map_err(|e| CoreError::Storage(format!("save spill: {e}")))?;
                Ok(())
            })
            .await
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        let session_id = session_id.to_string();
        let spill_id = spill_id.to_string();
        self.db
            .read_async(move |conn| {
                let content: Option<String> = conn
                    .query_row(
                        "SELECT content FROM spill_blobs WHERE session_id = ?1 AND spill_id = ?2",
                        params![session_id, spill_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Storage(format!("load spill: {e}")))?;
                Ok(content.map(Arc::from))
            })
            .await
    }
}
