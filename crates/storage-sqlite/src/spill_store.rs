//! SQLite-backed `SpillStorePort` for desktop/local single-file deployments.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use memstack_core::agent::spill::SpillStorePort;
use memstack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone)]
pub struct SqliteSpillStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteSpillStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }
}

#[async_trait]
impl SpillStorePort for SqliteSpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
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
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let content: Option<String> = conn
            .query_row(
                "SELECT content FROM spill_blobs WHERE session_id = ?1 AND spill_id = ?2",
                params![session_id, spill_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CoreError::Storage(format!("load spill: {e}")))?;
        Ok(content.map(Arc::from))
    }
}
