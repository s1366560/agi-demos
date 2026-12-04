//! File-backed spill storage for an already-authorized local scope.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_core::agent::spill::{validate_spill_key, SpillStorePort, MAX_BLOB_BYTES};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

const MAX_SCOPE_BYTES: usize = 32 * 1024 * 1024;
const MAX_SCOPE_ENTRIES: i64 = 256;

pub struct SqliteSpillStore {
    connection: Mutex<Connection>,
    scope: [String; 3],
    scope_bytes: i64,
}

impl SqliteSpillStore {
    /// Open the database selected by the trusted host. This adds only a
    /// versioned adapter-owned table and never modifies host user_version.
    /// All handles for one scope should use the same configured byte budget.
    pub fn open_for_authorized_scope(
        path: impl AsRef<Path>,
        tenant: impl Into<String>,
        project: impl Into<String>,
        account: impl Into<String>,
        scope_bytes: usize,
    ) -> CoreResult<Self> {
        let scope = [tenant.into(), project.into(), account.into()];
        for id in &scope {
            validate_spill_key(id, "scope")?;
        }
        if !(1..=MAX_SCOPE_BYTES).contains(&scope_bytes) {
            return Err(storage("invalid scope byte budget"));
        }
        let connection = Connection::open(path).map_err(storage)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(storage)?;
        initialize_schema(&connection).map_err(storage)?;
        Ok(Self {
            connection: Mutex::new(connection),
            scope,
            scope_bytes: scope_bytes as i64,
        })
    }
}

/// Add the versioned spill store table on the caller's connection.
/// The caller owns the transaction and the database's `user_version`.
pub fn initialize_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute(
        "CREATE TABLE IF NOT EXISTS agistack_spill_v1 (
            tenant_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            account_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            spill_id TEXT NOT NULL,
            content BLOB NOT NULL CHECK (typeof(content) = 'blob' AND length(content) <= 8388608),
            PRIMARY KEY (tenant_id, project_id, account_id, session_id, spill_id)
         )",
        [],
    )?;
    Ok(())
}

fn storage(error: impl std::fmt::Display) -> CoreError {
    CoreError::Storage(format!("sqlite spill store: {error}"))
}

#[async_trait]
impl SpillStorePort for SqliteSpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        validate_spill_key(session_id, spill_id)?;
        if content.len() > MAX_BLOB_BYTES {
            return Err(storage("blob byte limit exceeded"));
        }
        let [tenant, project, account] = &self.scope;
        let mut connection = self.connection.lock().map_err(storage)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;

        // Check an existing value before charging quota. Compare bytes in
        // SQLite rather than allocating a second copy in the Rust process.
        let existing: Option<bool> = transaction.query_row(
            "SELECT content = ?6 FROM agistack_spill_v1
             WHERE tenant_id=?1 AND project_id=?2 AND account_id=?3 AND session_id=?4 AND spill_id=?5",
            params![tenant, project, account, session_id, spill_id, content.as_bytes()],
            |row| row.get(0),
        ).optional().map_err(storage)?;
        if let Some(equal) = existing {
            return if equal {
                transaction.commit().map_err(storage)
            } else {
                Err(storage("spill identity already has different content"))
            };
        }

        let (count, used): (i64, i64) = transaction
            .query_row(
                "SELECT count(*), COALESCE(sum(length(content)), 0) FROM agistack_spill_v1
             WHERE tenant_id=?1 AND project_id=?2 AND account_id=?3",
                params![tenant, project, account],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(storage)?;
        if count >= MAX_SCOPE_ENTRIES
            || used.saturating_add(content.len() as i64) > self.scope_bytes
        {
            return Err(storage("scope quota exhausted"));
        }
        transaction.execute(
            "INSERT INTO agistack_spill_v1 (tenant_id, project_id, account_id, session_id, spill_id, content)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![tenant, project, account, session_id, spill_id, content.as_bytes()],
        ).map_err(storage)?;
        transaction.commit().map_err(storage)
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        validate_spill_key(session_id, spill_id)?;
        let [tenant, project, account] = &self.scope;
        let connection = self.connection.lock().map_err(storage)?;
        let stored: Option<Vec<u8>> = connection.query_row(
            "SELECT content FROM agistack_spill_v1
             WHERE tenant_id=?1 AND project_id=?2 AND account_id=?3 AND session_id=?4 AND spill_id=?5
             AND length(content) <= ?6",
            params![tenant, project, account, session_id, spill_id, MAX_BLOB_BYTES as i64],
            |row| row.get(0),
        ).optional().map_err(storage)?;
        stored
            .map(|bytes| {
                String::from_utf8(bytes)
                    .map(Arc::from)
                    .map_err(|_| storage("persisted spill is not UTF-8"))
            })
            .transpose()
    }
}
