//! Install SessionSurface storage without moving legacy data or routing reads
//! or writes through the new adapters. The Sidecar retains its exclusive lock.

use agistack_adapters_device::{session_store, spill_store};
use rusqlite::{Connection, TransactionBehavior};

pub(super) const DESKTOP_SESSION_SCHEMA_VERSION: i64 = 31;

pub(super) fn migrate(connection: &mut Connection) -> Result<(), String> {
    let failure = |error: rusqlite::Error| error.to_string();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failure)?;
    let version: i64 = transaction
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(failure)?;
    if version > DESKTOP_SESSION_SCHEMA_VERSION {
        return Err(format!("unsupported Sidecar user_version {version}"));
    }
    if version < DESKTOP_SESSION_SCHEMA_VERSION {
        // Older Sidecar bootstrap steps have already run on this connection.
        session_store::initialize_schema(&transaction).map_err(failure)?;
        spill_store::initialize_schema(&transaction).map_err(failure)?;
        transaction
            .pragma_update(None, "user_version", DESKTOP_SESSION_SCHEMA_VERSION)
            .map_err(failure)?;
    }
    transaction.commit().map_err(failure)
}

#[cfg(test)]
mod tests {
    use super::super::DesktopSessionStore;
    use super::*;
    use std::{fs, path::PathBuf};
    use uuid::Uuid;

    #[derive(Debug, PartialEq, Eq)]
    struct LegacyRows {
        conversation: String,
        receipt: String,
        installation_id: String,
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("sidecar-schema-v31-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            Self(dir.join("sessions.sqlite"))
        }

        fn v30() -> Self {
            let fixture = Self::new();
            // Start with the full host schema. Removing the two additive tables
            // reconstructs its v30 shape without hand-writing legacy bootstrap.
            drop(DesktopSessionStore::open(&fixture.0).unwrap());
            let connection = fixture.connect();
            connection
                .execute_batch(
                    "DROP TABLE agistack_session_surface_v1;
                     DROP TABLE agistack_spill_v1;
                     PRAGMA user_version = 30;
                     INSERT INTO desktop_conversations(
                        id, project_id, workspace_id, updated_at, value_json
                     ) VALUES ('c1','p1','w1','2026-01-01','{\"title\":\"Existing conversation\"}');
                     INSERT INTO desktop_new_task_sessions(
                        user_id, tenant_id, project_id, idempotency_key, payload_hash, workspace_id,
                        conversation_id, initial_message_id, response_json, created_at
                     ) VALUES ('u1','t1','p1','key','hash','w1','c1','m1',
                               '{\"receipt\":\"preserve me\"}','2026-01-01');",
                )
                .unwrap();
            fixture
        }

        fn connect(&self) -> Connection {
            Connection::open(&self.0).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    fn schema_version(connection: &Connection) -> i64 {
        connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    fn table_names(connection: &Connection) -> Vec<String> {
        connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn legacy_rows(connection: &Connection) -> LegacyRows {
        let query = |sql| connection.query_row(sql, [], |row| row.get(0)).unwrap();
        LegacyRows {
            conversation: query("SELECT value_json FROM desktop_conversations WHERE id='c1'"),
            receipt: query("SELECT response_json FROM desktop_new_task_sessions
                            WHERE user_id='u1' AND tenant_id='t1' AND project_id='p1' AND idempotency_key='key'"),
            installation_id: query("SELECT value_text FROM desktop_runtime_metadata WHERE key='installation_id'"),
        }
    }

    #[test]
    fn upgrades_a_file_without_copying_legacy_rows_and_reopens_idempotently() {
        let fixture = Fixture::v30();
        let connection = fixture.connect();
        assert_eq!(schema_version(&connection), 30);
        let old_rows = legacy_rows(&connection);
        let mut expected_tables = table_names(&connection);
        expected_tables.extend([
            "agistack_session_surface_v1".into(),
            "agistack_spill_v1".into(),
        ]);
        expected_tables.sort();
        drop(connection);

        for reopening in [false, true] {
            let store = DesktopSessionStore::open(&fixture.0).unwrap();
            let connection = store.connection().unwrap();
            assert_eq!(schema_version(&connection), DESKTOP_SESSION_SCHEMA_VERSION);
            assert_eq!(table_names(&connection), expected_tables);
            assert_eq!(legacy_rows(&connection), old_rows);
            for query in [
                "SELECT COUNT(*) FROM agistack_session_surface_v1",
                "SELECT COUNT(*) FROM agistack_spill_v1",
            ] {
                assert_eq!(
                    connection
                        .query_row(query, [], |row| row.get::<_, i64>(0))
                        .unwrap(),
                    i64::from(reopening)
                );
            }
            if !reopening {
                connection
                    .execute_batch(
                        "INSERT INTO agistack_session_surface_v1 VALUES ('session', 0, '{}');
                         INSERT INTO agistack_spill_v1
                            VALUES ('t1','p1','u1','session','spill',X'74657374');",
                    )
                    .unwrap();
            }
        }
    }

    #[test]
    fn second_ddl_failure_rolls_back_both_table_creation_and_version() {
        let fixture = Fixture::v30();
        let connection = fixture.connect();
        connection
            .execute_batch("CREATE INDEX agistack_spill_v1 ON desktop_conversations(updated_at)")
            .unwrap();
        let tables = table_names(&connection);
        let rows = legacy_rows(&connection);
        drop(connection);

        let error = DesktopSessionStore::open(&fixture.0)
            .err()
            .expect("DDL collision");
        assert!(error.contains("agistack_spill_v1"), "{error}");
        let connection = fixture.connect();
        assert_eq!(schema_version(&connection), 30);
        assert_eq!(table_names(&connection), tables);
        assert_eq!(legacy_rows(&connection), rows);
        connection
            .execute_batch("DROP INDEX agistack_spill_v1")
            .unwrap();
        drop(connection);

        let store = DesktopSessionStore::open(&fixture.0).unwrap();
        assert_eq!(schema_version(&store.connection().unwrap()), 31);
    }

    #[test]
    fn rejects_future_versions_before_bootstrap_or_migration() {
        let fixture = Fixture::new();
        fixture
            .connect()
            .pragma_update(None, "user_version", 32)
            .unwrap();
        let error = DesktopSessionStore::open(&fixture.0)
            .err()
            .expect("future version");
        assert!(
            error.contains("newer than supported schema version 31"),
            "{error}"
        );
        let connection = fixture.connect();
        assert_eq!(schema_version(&connection), 32);
        assert!(table_names(&connection).is_empty());
    }
}
