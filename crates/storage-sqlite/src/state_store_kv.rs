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
}
