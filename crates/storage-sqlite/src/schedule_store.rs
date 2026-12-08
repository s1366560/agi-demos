//! SQLite-backed persistence for recurring and one-shot civil-time schedules.

use std::sync::{Arc, Mutex};

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredScheduleRow {
    pub id: String,
    pub scope_id: String,
    pub title: String,
    pub kind: String,
    pub payload_json: String,
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone)]
pub struct SqliteScheduleStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteScheduleStore {
    pub(crate) fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    pub fn upsert(&self, row: &StoredScheduleRow) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        conn.execute(
            "INSERT INTO schedules
                (id, scope_id, title, kind, payload_json, next_fire_at_ms, active, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                kind = excluded.kind,
                payload_json = excluded.payload_json,
                next_fire_at_ms = excluded.next_fire_at_ms,
                active = excluded.active,
                updated_at_ms = excluded.updated_at_ms",
            params![
                row.id,
                row.scope_id,
                row.title,
                row.kind,
                row.payload_json,
                row.next_fire_at_ms,
                i64::from(row.active),
                row.created_at_ms,
                row.updated_at_ms,
            ],
        )
        .map_err(|e| CoreError::Storage(format!("upsert schedule: {e}")))?;
        Ok(())
    }

    pub fn list_all(&self) -> CoreResult<Vec<StoredScheduleRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT id, scope_id, title, kind, payload_json, next_fire_at_ms, active, created_at_ms, updated_at_ms
                 FROM schedules
                 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(|e| CoreError::Storage(format!("prepare list schedules: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(StoredScheduleRow {
                    id: r.get(0)?,
                    scope_id: r.get(1)?,
                    title: r.get(2)?,
                    kind: r.get(3)?,
                    payload_json: r.get(4)?,
                    next_fire_at_ms: r.get(5)?,
                    active: r.get::<_, i64>(6)? != 0,
                    created_at_ms: r.get(7)?,
                    updated_at_ms: r.get(8)?,
                })
            })
            .map_err(|e| CoreError::Storage(format!("query schedules: {e}")))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(format!("decode schedules: {e}")))?;
        Ok(rows)
    }

    pub fn cancel(&self, id: &str, now_ms: i64) -> CoreResult<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        let updated = conn
            .execute(
                "UPDATE schedules SET active = 0, next_fire_at_ms = NULL, updated_at_ms = ?1 WHERE id = ?2",
                params![now_ms, id],
            )
            .map_err(|e| CoreError::Storage(format!("cancel schedule: {e}")))?;
        Ok(updated > 0)
    }

    pub fn update_next_fire(
        &self,
        id: &str,
        next_fire_at_ms: Option<i64>,
        active: bool,
        now_ms: i64,
    ) -> CoreResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| CoreError::Storage("sqlite lock poisoned".into()))?;
        conn.execute(
            "UPDATE schedules SET next_fire_at_ms = ?1, active = ?2, updated_at_ms = ?3 WHERE id = ?4",
            params![next_fire_at_ms, i64::from(active), now_ms, id],
        )
        .map_err(|e| CoreError::Storage(format!("update schedule next fire: {e}")))?;
        Ok(())
    }
}
