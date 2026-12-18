//! SQLite-backed `MemoryRepository` using WAL readers and `spawn_blocking`.

use std::sync::{Arc, Mutex};

use agistack_core::model::Memory;
use agistack_core::ports::legacy_memory::{
    LegacyMemoryScope, LegacyMemoryWriteLease, LocalMemoryWriteLease,
};
use agistack_core::ports::{CoreError, CoreResult, MemoryRepository};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension};

use crate::pool::SqliteDb;

#[derive(Clone)]
pub struct SqliteMemoryStore {
    db: SqliteDb,
}

impl SqliteMemoryStore {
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
impl MemoryRepository for SqliteMemoryStore {
    async fn begin_legacy_write(
        &self,
        project_id: &str,
        _memory_id: Option<&str>,
    ) -> CoreResult<Box<dyn LegacyMemoryWriteLease>> {
        Ok(Box::new(LocalMemoryWriteLease(LegacyMemoryScope {
            project_id: project_id.to_string(),
            tenant_id: None,
        })))
    }

    async fn close_write_admission(&self) {}

    async fn save(&self, memory: Memory) -> CoreResult<Memory> {
        self.persist(memory, None).await
    }

    async fn save_for_index(&self, memory: Memory, revision: &str) -> CoreResult<Memory> {
        self.persist(memory, Some(revision)).await
    }

    async fn find_by_id(&self, id: &str) -> CoreResult<Option<Memory>> {
        let id = id.to_string();
        self.db
            .read_async(move |conn| {
                let raw: Option<String> = conn
                    .query_row(
                        "SELECT payload_json FROM memories WHERE id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                match raw {
                    Some(s) => Ok(Some(
                        serde_json::from_str(&s).map_err(|e| CoreError::Storage(e.to_string()))?,
                    )),
                    None => Ok(None),
                }
            })
            .await
    }

    async fn list_by_project(
        &self,
        project_id: &str,
        limit: usize,
        offset: usize,
    ) -> CoreResult<Vec<Memory>> {
        let project_id = project_id.to_string();
        self.db
            .read_async(move |conn| {
                let lim = i64::try_from(limit).unwrap_or(i64::MAX);
                let off = i64::try_from(offset).unwrap_or(0);
                let mut stmt = conn
                    .prepare(
                        "SELECT payload_json FROM memories
                         WHERE project_id = ?1
                         ORDER BY updated_at_ms DESC, id ASC
                         LIMIT ?2 OFFSET ?3",
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let rows = stmt
                    .query_map(params![project_id, lim, off], |r| r.get::<_, String>(0))
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let mut out = Vec::new();
                for row in rows {
                    let raw = row.map_err(|e| CoreError::Storage(e.to_string()))?;
                    out.push(
                        serde_json::from_str(&raw)
                            .map_err(|e| CoreError::Storage(e.to_string()))?,
                    );
                }
                Ok(out)
            })
            .await
    }

    async fn delete(&self, id: &str) -> CoreResult<bool> {
        let id = id.to_string();
        self.db
            .write_async(move |conn| {
                let tx = conn
                    .transaction()
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                tx.execute(
                    "DELETE FROM memory_vectors WHERE item_id=?1 AND project_id IN (
                    SELECT project_id FROM memories WHERE id=?1
                )",
                    params![id],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
                let changed = tx
                    .execute("DELETE FROM memories WHERE id = ?1", params![id])
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                tx.commit().map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(changed > 0)
            })
            .await
    }
}

impl SqliteMemoryStore {
    async fn persist(&self, memory: Memory, revision: Option<&str>) -> CoreResult<Memory> {
        let mut payload =
            serde_json::to_value(&memory).map_err(|e| CoreError::Storage(e.to_string()))?;
        if let Some(token) = revision {
            payload["_memory_revision"] = serde_json::Value::String(token.into());
        }
        let json = payload.to_string();
        self.db.write_async(move |conn| {
            let tx=conn.transaction().map_err(|e|CoreError::Storage(e.to_string()))?;
            // Serialize invalidation with edits and conditional late writers.
            tx.execute(
                "DELETE FROM memory_vectors WHERE item_id=?1 AND project_id IN (
                  SELECT project_id FROM memories WHERE id=?1
                )", params![memory.id],
            ).map_err(|e| CoreError::Storage(e.to_string()))?;
                let changed=tx.execute(
                    "INSERT INTO memories (id, project_id, title, content, payload_json, created_at_ms, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                       title = excluded.title,
                       content = excluded.content,
                       payload_json = excluded.payload_json,
                       updated_at_ms = excluded.updated_at_ms
                     WHERE memories.project_id = excluded.project_id",
                    params![
                        memory.id,
                        memory.project_id,
                        memory.title,
                        memory.content,
                        json,
                        memory.created_at_ms,
                        memory.created_at_ms,
                    ],
                )
                .map_err(|e| CoreError::Storage(e.to_string()))?;
                if changed!=1 {return Err(CoreError::Storage("memory project mismatch".into()));}
                tx.commit().map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok(memory)
            })
            .await
    }
}
