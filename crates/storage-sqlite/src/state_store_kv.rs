//! Indexed `runtime_settings` KV methods (sync + async `spawn_blocking`) for [`SqliteStateStore`].

use agistack_core::ports::{CoreError, CoreResult};
use rusqlite::{params, Connection, OptionalExtension};

use crate::sql_util::{escape_like_prefix, prefix_upper_bound};
use crate::state_store::{SqliteStateStore, StoredSettingRow};

fn map_setting_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredSettingRow> {
    Ok(StoredSettingRow {
        namespace: r.get(0)?,
        value_json: r.get(1)?,
        updated_at_ms: r.get(2)?,
    })
}

fn save_setting_on(
    conn: &Connection,
    namespace: &str,
    value_json: &str,
    updated_at_ms: i64,
) -> CoreResult<()> {
    conn.execute(
        "INSERT INTO runtime_settings (namespace, value_json, updated_at_ms)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(namespace) DO UPDATE SET
           value_json = excluded.value_json,
           updated_at_ms = excluded.updated_at_ms",
        params![namespace, value_json, updated_at_ms],
    )
    .map_err(|e| CoreError::Storage(format!("save runtime setting: {e}")))?;
    Ok(())
}

fn get_setting_on(conn: &Connection, namespace: &str) -> CoreResult<Option<StoredSettingRow>> {
    conn.query_row(
        "SELECT namespace, value_json, updated_at_ms
         FROM runtime_settings
         WHERE namespace = ?1",
        params![namespace],
        map_setting_row,
    )
    .optional()
    .map_err(|e| CoreError::Storage(format!("get runtime setting: {e}")))
}

fn delete_setting_on(conn: &Connection, namespace: &str) -> CoreResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM runtime_settings WHERE namespace = ?1",
            params![namespace],
        )
        .map_err(|e| CoreError::Storage(format!("delete runtime setting: {e}")))?;
    Ok(changed > 0)
}

fn list_settings_prefix_on(conn: &Connection, prefix: &str) -> CoreResult<Vec<StoredSettingRow>> {
    if prefix.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, value_json, updated_at_ms
                 FROM runtime_settings
                 ORDER BY namespace ASC",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], map_setting_row)
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        return Ok(rows);
    }

    let like_pat = escape_like_prefix(prefix);
    if let Some(upper) = prefix_upper_bound(prefix) {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, value_json, updated_at_ms
                 FROM runtime_settings
                 WHERE namespace >= ?1
                   AND namespace < ?2
                   AND namespace LIKE ?3 ESCAPE '\\'
                   AND substr(namespace, 1, length(?1)) = ?1
                 ORDER BY namespace ASC",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![prefix, upper, like_pat], map_setting_row)
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(rows)
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT namespace, value_json, updated_at_ms
                 FROM runtime_settings
                 WHERE namespace >= ?1
                   AND namespace LIKE ?2 ESCAPE '\\'
                   AND substr(namespace, 1, length(?1)) = ?1
                 ORDER BY namespace ASC",
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![prefix, like_pat], map_setting_row)
            .map_err(|e| CoreError::Storage(e.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| CoreError::Storage(e.to_string()))?;
        Ok(rows)
    }
}

impl SqliteStateStore {
    pub fn save_setting(
        &self,
        namespace: &str,
        value_json: &str,
        updated_at_ms: i64,
    ) -> CoreResult<()> {
        self.db
            .write_sync(|conn| save_setting_on(conn, namespace, value_json, updated_at_ms))
    }

    pub async fn save_setting_async(
        &self,
        namespace: String,
        value_json: String,
        updated_at_ms: i64,
    ) -> CoreResult<()> {
        self.db
            .write_async(move |conn| save_setting_on(conn, &namespace, &value_json, updated_at_ms))
            .await
    }

    pub fn load_settings(&self) -> CoreResult<Vec<StoredSettingRow>> {
        self.db.read_sync(|conn| list_settings_prefix_on(conn, ""))
    }

    pub fn get_setting(&self, namespace: &str) -> CoreResult<Option<StoredSettingRow>> {
        self.db.read_sync(|conn| get_setting_on(conn, namespace))
    }

    pub async fn get_setting_async(
        &self,
        namespace: String,
    ) -> CoreResult<Option<StoredSettingRow>> {
        self.db
            .read_async(move |conn| get_setting_on(conn, &namespace))
            .await
    }

    pub fn delete_setting(&self, namespace: &str) -> CoreResult<bool> {
        self.db
            .write_sync(|conn| delete_setting_on(conn, namespace))
    }

    pub async fn delete_setting_async(&self, namespace: String) -> CoreResult<bool> {
        self.db
            .write_async(move |conn| delete_setting_on(conn, &namespace))
            .await
    }

    pub fn list_settings_prefix(&self, prefix: &str) -> CoreResult<Vec<StoredSettingRow>> {
        self.db
            .read_sync(|conn| list_settings_prefix_on(conn, prefix))
    }

    pub async fn list_settings_prefix_async(
        &self,
        prefix: String,
    ) -> CoreResult<Vec<StoredSettingRow>> {
        self.db
            .read_async(move |conn| list_settings_prefix_on(conn, &prefix))
            .await
    }
    /// Listing scoped keys must not materialize an entire card history.
    pub async fn list_setting_keys(&self, prefix: String) -> CoreResult<Vec<String>> {
        self.db.read_async(move |conn| {
            let upper = prefix_upper_bound(&prefix);
            let sql = if upper.is_some() {
                "SELECT namespace FROM runtime_settings WHERE namespace >= ?1 AND namespace < ?2 ORDER BY namespace"
            } else {
                "SELECT namespace FROM runtime_settings WHERE namespace >= ?1 AND ?2 IS NULL ORDER BY namespace"
            };
            let mut query = conn.prepare(sql).map_err(storage_error)?;
            let keys = query.query_map(params![prefix, upper], |row| row.get(0))
                .map_err(storage_error)?;
            keys.collect::<Result<Vec<_>,_>>().map_err(storage_error)
        }).await
    }

    /// The indexed key range is the stream. Keep the legacy zero-padded
    /// layout so an upgrade can continue appending without rewriting bodies.
    pub async fn append_setting_once(
        &self,
        prefix: String,
        item: String,
        body: String,
        now: i64,
        check: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> CoreResult<String> {
        self.db
            .write_async(move |conn| {
                let tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(storage_error)?;
                let authorize = || {
                    check()
                        .then_some(())
                        .ok_or_else(|| CoreError::Storage("storage authority expired".into()))
                };
                authorize()?;
                let saved = append_on(&tx, &prefix, &item, body, now)?;
                authorize()?;
                tx.commit().map_err(storage_error)?;
                Ok(saved)
            })
            .await
    }
}

fn storage_error(err: rusqlite::Error) -> CoreError {
    CoreError::Storage(err.to_string())
}

fn append_on(
    tx: &rusqlite::Transaction<'_>,
    prefix: &str,
    item: &str,
    body: String,
    now: i64,
) -> CoreResult<String> {
    let invalid = || CoreError::Storage("invalid record sequence".into());
    let upper = prefix_upper_bound(prefix).ok_or_else(invalid)?;
    // IDs may contain colons or wildcard characters. Match the entire
    // suffix after the sixteen sequence digits, including the separator.
    let prior: Option<String> = tx
        .query_row(
            "SELECT value_json FROM runtime_settings WHERE namespace >= ?1 AND namespace < ?2
         AND substr(namespace,length(?1)+17) = ?3 LIMIT 1",
            params![prefix, upper, format!(":{item}")],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_error)?;
    if let Some(value) = prior {
        return Ok(value);
    }
    let last: Option<String> = tx
        .query_row(
            "SELECT namespace FROM runtime_settings WHERE namespace >= ?1 AND namespace < ?2
         ORDER BY namespace DESC LIMIT 1",
            params![prefix, upper],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_error)?;
    let next = match last {
        None => 0,
        Some(key) => {
            key.strip_prefix(prefix)
                .and_then(|s| s.split_once(':'))
                .filter(|(s, _)| s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|(n, _)| n.parse::<u64>().ok())
                .filter(|n| *n < 9_999_999_999_999_999)
                .ok_or_else(invalid)?
                + 1
        }
    };
    tx.execute(
        "INSERT INTO runtime_settings(namespace,value_json,updated_at_ms) VALUES(?1,?2,?3)",
        params![format!("{prefix}{next:016}:{item}"), body, now],
    )
    .map_err(storage_error)?;
    Ok(body)
}
