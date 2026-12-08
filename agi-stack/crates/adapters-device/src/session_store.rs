//! Explicitly opened, file-backed SessionSurface store. The host owns database
//! scoping and may install the schema without opening an adapter.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use agistack_core::agent::session::{SessionEventEnvelope, SessionPersistencePort};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub struct SqliteSessionPersistence {
    conn: Mutex<Connection>,
}

impl SqliteSessionPersistence {
    /// Open the explicitly supplied database. Do not modify its user_version:
    /// that pragma describes the host database, not this adapter's table.
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let conn = Connection::open(path).map_err(storage)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(storage)?;
        initialize_schema(&conn).map_err(storage)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> CoreResult<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(storage)
    }
}

/// Add the versioned session surface table on the caller's connection.
/// The caller owns the transaction and the database's `user_version`.
pub fn initialize_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute(
        "CREATE TABLE IF NOT EXISTS agistack_session_surface_v1 (
            session_id TEXT NOT NULL,
            seq INTEGER NOT NULL CHECK (seq >= 0),
            envelope_json TEXT NOT NULL,
            PRIMARY KEY (session_id, seq)
        )",
        [],
    )?;
    Ok(())
}

fn storage(error: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("sqlite session surface: {error}"))
}

#[async_trait]
impl SessionPersistencePort for SqliteSessionPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let Some(first) = events.first() else {
            return Ok(());
        };
        let mut rows = Vec::with_capacity(events.len());
        for (offset, event) in events.iter().enumerate() {
            if first.seq.checked_add(offset as u64) != Some(event.seq) {
                return Err(storage("append batch is not contiguous"));
            }
            rows.push((
                i64::try_from(event.seq).map_err(storage)?,
                serde_json::to_string(event).map_err(storage)?,
            ));
        }

        // Acquire SQLite's writer reservation before reading the current tail.
        // A second connection can only inspect the tail after the first writer
        // commits or rolls back, so a stale batch gets a conflict, never a prefix.
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let tail: Option<i64> = tx
            .query_row(
                "SELECT seq FROM agistack_session_surface_v1
             WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
                [session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        let next = match tail {
            Some(seq) => seq
                .checked_add(1)
                .ok_or_else(|| storage("sequence exhausted"))?,
            None => 0,
        };
        if rows[0].0 != next {
            return Err(storage(format!(
                "append conflict: expected next sequence {next}, supplied {}",
                first.seq,
            )));
        }
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO agistack_session_surface_v1 (session_id, seq, envelope_json)
                 VALUES (?1, ?2, ?3)",
                )
                .map_err(storage)?;
            for (seq, json) in rows {
                insert
                    .execute(params![session_id, seq, json])
                    .map_err(storage)?;
            }
        }
        tx.commit().map_err(storage)
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, envelope_json FROM agistack_session_surface_v1
             WHERE session_id = ?1 ORDER BY seq ASC",
            )
            .map_err(storage)?;
        let mut rows = stmt.query([session_id]).map_err(storage)?;
        let mut events = Vec::new();
        while let Some(row) = rows.next().map_err(storage)? {
            let seq = u64::try_from(row.get::<_, i64>(0).map_err(storage)?).map_err(storage)?;
            let json: String = row.get(1).map_err(storage)?;
            let event: SessionEventEnvelope = serde_json::from_str(&json).map_err(storage)?;
            if seq != events.len() as u64 || seq != event.seq {
                return Err(storage("persisted session sequence is inconsistent"));
            }
            events.push(event);
        }
        Ok(events)
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT session_id FROM agistack_session_surface_v1 ORDER BY session_id",
            )
            .map_err(storage)?;
        let rows = stmt.query_map([], |row| row.get(0)).map_err(storage)?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
            .map_err(storage)
    }
}

#[cfg(test)]
mod tests;
