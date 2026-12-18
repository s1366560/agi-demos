//! Tests for bounded WAL reader pool concurrency, panic safety, fail-closed
//! `application_id` / `user_version` preflight, incremental v5 migrations, and
//! `SqliteProjectionCheckpointStore`.

use agistack_core::agent::projections::{
    ProjectionCheckpoint, SessionProjectionRegistry, PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionHeader, SessionLog,
    SessionPersistencePort, SurfaceOp, TurnEndReason,
};
use agistack_core::ports::{CoreError, ProjectionCheckpointPort};
use rusqlite::{params, Connection};

use crate::schema::{AGISTACK_APPLICATION_ID, CURRENT_SCHEMA_VERSION};
use crate::SqliteStore;

fn make_header(sid: &str, tenant: &str, ts: u64) -> SessionHeader {
    SessionHeader {
        visibility: Default::default(),
        session_id: sid.into(),
        tenant_id: tenant.into(),
        format_version: 3,
        parent_session_id: None,
        inherited_event_count: 0,
        agent_preset: None,
        title: Some(format!("Session {sid}")),
        workspace_root: None,
        workspace_binding: None,
        pinned: false,
        archived: false,
        created_at_ms: ts,
        updated_at_ms: ts,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wal_reader_pool_handles_concurrent_reads_and_writes_without_busy_errors() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("wal_concurrent.db");
    let store = SqliteStore::open(&db_path).unwrap();
    assert!((4..=8).contains(&store.reader_pool_size()));
    assert_eq!(SqliteStore::open_in_memory().unwrap().reader_pool_size(), 0);

    // Reader connection rejects writes due to SQLITE_OPEN_READ_ONLY + PRAGMA query_only = ON.
    let write_on_reader = store.db.read_sync(|conn| {
        conn.execute(
            "INSERT INTO runtime_settings (namespace, value_json, updated_at_ms) VALUES ('x', '1', 1)",
            [],
        )
        .map_err(|e| CoreError::Storage(e.to_string()))
    });
    assert!(
        write_on_reader.is_err(),
        "reader connection must be read-only"
    );

    // Seed an initial session so concurrent readers always have live rows.
    let sessions = store.sessions();
    sessions
        .write_header(&make_header("seed", "default", 10))
        .await
        .unwrap();
    let mut seed_log = SessionLog::new("seed");
    seed_log
        .append(
            SessionEventPayload::UserMessage {
                message_id: "m0".into(),
                content: vec![ContentBlock::Text {
                    text: "concurrent wal benchmark keyword".into(),
                }],
                source: MessageSource::User,
            },
            11,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
    sessions
        .append_events("seed", seed_log.events())
        .await
        .unwrap();

    // Spawn 8 concurrent writers and 16 concurrent readers.
    let mut tasks = Vec::new();
    for w in 0..8usize {
        let s = store.sessions();
        tasks.push(tokio::spawn(async move {
            let sid = format!("writer-{w}");
            s.write_header(&make_header(&sid, "default", 100 + w as u64))
                .await
                .unwrap();
            let mut log = SessionLog::new(&sid);
            for i in 0..5u64 {
                log.append(
                    SessionEventPayload::UserMessage {
                        message_id: format!("m-{w}-{i}"),
                        content: vec![ContentBlock::Text {
                            text: format!("concurrent payload {w}-{i}"),
                        }],
                        source: MessageSource::User,
                    },
                    200 + i,
                    Some(SurfaceOp::Append),
                    vec![],
                    "",
                    false,
                )
                .unwrap();
            }
            s.append_events(&sid, log.events()).await.unwrap();
        }));
    }
    for _ in 0..16usize {
        let s = store.sessions();
        tasks.push(tokio::spawn(async move {
            for _ in 0..10 {
                let evs = s.load_events("seed").await.unwrap();
                assert_eq!(evs.len(), 1);
                let _ = s.list_session_headers().await.unwrap();
                let hits = SessionPersistencePort::search_sessions(&s, "keyword", 10)
                    .await
                    .unwrap();
                assert_eq!(hits.len(), 1);
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }

    for w in 0..8usize {
        let sid = format!("writer-{w}");
        assert_eq!(sessions.load_events(&sid).await.unwrap().len(), 5);
    }
}

#[test]
fn reader_pool_recovers_connection_after_closure_panic() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("panic_recovery.db")).unwrap();
    let pool_size = store.reader_pool_size();
    assert_eq!(pool_size, 4);

    // Trigger more panics than total pool capacity; every guard must return its connection.
    for _ in 0..(pool_size * 2) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = store.db.read_sync::<_, ()>(|_conn| {
                panic!("simulated reader panic");
            });
        }));
        assert!(res.is_err());
    }

    // Subsequent reads still succeed without deadlocking or starving.
    let ok: i64 = store
        .db
        .read_sync(|conn| {
            conn.query_row("SELECT 1", [], |r| r.get(0))
                .map_err(|e| CoreError::Storage(e.to_string()))
        })
        .unwrap();
    assert_eq!(ok, 1);
}

#[test]
fn wal_read_snapshot_holds_point_in_time_view_and_rolls_back_on_panic() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("wal_snapshot.db")).unwrap();
    store.state().save_setting("snap:k1", "\"v1\"", 10).unwrap();

    // 1. Concurrent writer commits while a pooled reader holds a `BEGIN DEFERRED` snapshot:
    //    the writer must not block, and the reader must continue observing the pre-commit view.
    let b_read_started = Arc::new(Barrier::new(2));
    let b_write_done = Arc::new(Barrier::new(2));
    let reader_db = store.db.clone();
    let r_started = Arc::clone(&b_read_started);
    let r_written = Arc::clone(&b_write_done);

    let reader_handle = std::thread::spawn(move || {
        reader_db
            .read_snapshot_sync(move |conn| {
                let first: String = conn
                    .query_row(
                        "SELECT value_json FROM runtime_settings WHERE namespace = 'snap:k1'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                assert_eq!(first, "\"v1\"");
                r_started.wait();
                r_written.wait();
                let second: String = conn
                    .query_row(
                        "SELECT value_json FROM runtime_settings WHERE namespace = 'snap:k1'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                let k2_count: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM runtime_settings WHERE namespace = 'snap:k2'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| CoreError::Storage(e.to_string()))?;
                Ok((second, k2_count))
            })
            .unwrap()
    });

    b_read_started.wait();
    store.state().save_setting("snap:k1", "\"v2\"", 20).unwrap();
    store
        .state()
        .save_setting("snap:k2", "\"new\"", 21)
        .unwrap();
    b_write_done.wait();

    let (second_seen, k2_seen) = reader_handle.join().unwrap();
    assert_eq!(
        second_seen, "\"v1\"",
        "WAL read snapshot must hold pre-commit value across concurrent writer commits"
    );
    assert_eq!(
        k2_seen, 0,
        "WAL read snapshot must not see rows inserted after snapshot started"
    );
    // Fresh read after snapshot ends observes committed writer state.
    assert_eq!(
        store
            .state()
            .get_setting("snap:k1")
            .unwrap()
            .unwrap()
            .value_json,
        "\"v2\""
    );
    assert_eq!(
        store
            .state()
            .get_setting("snap:k2")
            .unwrap()
            .unwrap()
            .value_json,
        "\"new\""
    );

    // 2. Panicking inside `read_snapshot_sync` (with an active WAL read tx) AND inside
    //    a raw `read_sync` that manually started `BEGIN DEFERRED` must always roll back
    //    and leave every pooled reader connection in autocommit mode.
    let pool_size = store.reader_pool_size();
    for i in 0..(pool_size * 2) {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if i % 2 == 0 {
                let _ = store.db.read_snapshot_sync::<_, ()>(|conn| {
                    let _: i64 = conn.query_row("SELECT 1", [], |r| r.get(0)).unwrap();
                    assert!(!conn.is_autocommit());
                    panic!("simulated snapshot reader panic");
                });
            } else {
                let _ = store.db.read_sync::<_, ()>(|conn| {
                    conn.execute_batch("BEGIN DEFERRED;").unwrap();
                    let _: i64 = conn.query_row("SELECT 1", [], |r| r.get(0)).unwrap();
                    assert!(!conn.is_autocommit());
                    panic!("simulated raw tx reader panic");
                });
            }
        }));
        assert!(res.is_err());
    }

    // Check every pooled reader is back in autocommit mode and usable.
    for _ in 0..(pool_size * 2) {
        let auto = store.db.read_sync(|conn| Ok(conn.is_autocommit())).unwrap();
        assert!(
            auto,
            "returned pooled reader must always be in autocommit mode after panic"
        );
    }
}

#[test]
fn preflight_rejects_foreign_and_corrupt_dbs_without_mutating_bytes_or_creating_sidecars() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Foreign positive application_id (0x12345678).
    let foreign_pos = dir.path().join("foreign_pos.db");
    {
        let conn = Connection::open(&foreign_pos).unwrap();
        conn.execute_batch(
            "PRAGMA application_id = 0x12345678;
             CREATE TABLE foreign_records (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO foreign_records VALUES (1, 'precious');",
        )
        .unwrap();
    }
    let before_pos = std::fs::read(&foreign_pos).unwrap();
    let err = SqliteStore::open(&foreign_pos).err().unwrap();
    assert!(
        err.to_string().contains("application_id"),
        "expected application_id error, got {err}"
    );
    assert_eq!(std::fs::read(&foreign_pos).unwrap(), before_pos);
    assert!(!dir.path().join("foreign_pos.db-wal").exists());
    assert!(!dir.path().join("foreign_pos.db-shm").exists());

    // 2. Foreign high-bit application_id (0xDEADBEEF, stored in SQLite as signed i32 -559038737).
    let foreign_neg = dir.path().join("foreign_neg.db");
    {
        let conn = Connection::open(&foreign_neg).unwrap();
        conn.execute_batch(
            "PRAGMA application_id = -559038737;
             CREATE TABLE other_app (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
    }
    let before_neg = std::fs::read(&foreign_neg).unwrap();
    assert_eq!(&before_neg[68..72], &0xDEAD_BEEFu32.to_be_bytes());
    let err = SqliteStore::open(&foreign_neg).err().unwrap();
    assert!(err.to_string().contains("DEADBEEF"), "got {err}");
    assert_eq!(std::fs::read(&foreign_neg).unwrap(), before_neg);
    assert!(!dir.path().join("foreign_neg.db-wal").exists());
    assert!(!dir.path().join("foreign_neg.db-shm").exists());

    // 3. Foreign DB with application_id = 0 and unrecognized table.
    let foreign_zero = dir.path().join("foreign_zero.db");
    {
        let conn = Connection::open(&foreign_zero).unwrap();
        conn.execute_batch(
            "CREATE TABLE foreign_records (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO foreign_records VALUES (1, 'untouched');",
        )
        .unwrap();
    }
    let before_zero = std::fs::read(&foreign_zero).unwrap();
    let err = SqliteStore::open(&foreign_zero).err().unwrap();
    assert!(err.to_string().contains("foreign_records"), "got {err}");
    assert_eq!(std::fs::read(&foreign_zero).unwrap(), before_zero);
    assert!(!dir.path().join("foreign_zero.db-wal").exists());
    assert!(!dir.path().join("foreign_zero.db-shm").exists());

    // 4. Non-SQLite corrupt file.
    let garbage = dir.path().join("garbage.db");
    let raw_garbage = b"definitely not a sqlite database file".to_vec();
    std::fs::write(&garbage, &raw_garbage).unwrap();
    assert!(SqliteStore::open(&garbage).is_err());
    assert_eq!(std::fs::read(&garbage).unwrap(), raw_garbage);
    assert!(!dir.path().join("garbage.db-wal").exists());

    // 5. Future user_version = 6 with valid application_id.
    let future_db = dir.path().join("future.db");
    {
        let conn = Connection::open(&future_db).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};
             PRAGMA user_version = {};
             CREATE TABLE session_headers (session_id TEXT PRIMARY KEY);",
            CURRENT_SCHEMA_VERSION + 1
        ))
        .unwrap();
    }
    let before_future = std::fs::read(&future_db).unwrap();
    let err = SqliteStore::open(&future_db).err().unwrap();
    assert!(err.to_string().contains("user_version"), "got {err}");
    assert_eq!(std::fs::read(&future_db).unwrap(), before_future);
    assert!(!dir.path().join("future.db-wal").exists());

    // 6. Fresh 0-byte file opens cleanly and migrates to v5.
    let zero_byte = dir.path().join("empty.db");
    std::fs::File::create(&zero_byte).unwrap();
    let opened = SqliteStore::open(&zero_byte).unwrap();
    let (app_id, ver): (i64, i64) = opened
        .db
        .read_sync(|c| {
            let a = c
                .query_row("PRAGMA application_id", [], |r| r.get(0))
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            let v = c
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok((a, v))
        })
        .unwrap();
    assert_eq!((app_id as i32) as u32, AGISTACK_APPLICATION_ID);
    assert_eq!(ver, CURRENT_SCHEMA_VERSION);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v4_database_migrates_to_v5_and_projection_checkpoints_roundtrip_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("v4_upgrade.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA application_id = 0x41474953;
             PRAGMA user_version = 4;
             CREATE TABLE session_headers (
                 session_id TEXT PRIMARY KEY NOT NULL,
                 tenant_id TEXT NOT NULL DEFAULT 'default',
                 format_version INTEGER NOT NULL DEFAULT 3,
                 parent_session_id TEXT,
                 inherited_event_count INTEGER NOT NULL DEFAULT 0,
                 agent_preset TEXT,
                 title TEXT,
                 workspace_root TEXT,
                 pinned INTEGER NOT NULL DEFAULT 0,
                 archived INTEGER NOT NULL DEFAULT 0,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             CREATE TABLE memory_vectors (
                 project_id TEXT NOT NULL,
                 item_id TEXT NOT NULL,
                 vector_json TEXT NOT NULL,
                 PRIMARY KEY (project_id, item_id)
             );
             CREATE TABLE runtime_settings (
                 namespace TEXT PRIMARY KEY NOT NULL,
                 value_json TEXT NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             INSERT INTO session_headers (session_id, tenant_id, format_version, inherited_event_count, created_at_ms, updated_at_ms)
             VALUES ('legacy-v4', '   ', 3, 0, 10, 10);
             INSERT INTO runtime_settings (namespace, value_json, updated_at_ms) VALUES
                 ('kv:default:p1:deleted_key', 'null', 10),
                 ('kv:default:p1:live_key', '\"alive\"', 11),
                 ('llm', 'null', 12),
                 ('KV:uppercase_non_kv', 'null', 13),
                 ('Kv:mixed_non_kv', 'null', 14),
                 ('other_ns', 'null', 15);",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db_path).unwrap();
    // Legacy blank tenant normalized; legacy lowercase kv: tombstone purged;
    // case-sensitive non-kv / uppercase KV: 'null' rows untouched.
    assert_eq!(
        store
            .sessions()
            .read_header("legacy-v4")
            .unwrap()
            .unwrap()
            .tenant_id,
        "default"
    );
    assert!(store
        .state()
        .get_setting("kv:default:p1:deleted_key")
        .unwrap()
        .is_none());
    assert!(store
        .state()
        .get_setting("kv:default:p1:live_key")
        .unwrap()
        .is_some());
    assert!(store.state().get_setting("llm").unwrap().is_some());
    assert!(
        store
            .state()
            .get_setting("KV:uppercase_non_kv")
            .unwrap()
            .is_some(),
        "v5 kv: purge must be strictly case-sensitive and preserve KV: keys"
    );
    assert!(store
        .state()
        .get_setting("Kv:mixed_non_kv")
        .unwrap()
        .is_some());
    assert!(store.state().get_setting("other_ns").unwrap().is_some());

    // Build a multi-event session, checkpoint mid-way, reopen DB, restore & resume.
    let mut log = SessionLog::new("s-cp");
    log.append(
        SessionEventPayload::TurnStart { turn: 1 },
        100,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    log.append(
        SessionEventPayload::UserMessage {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "hello checkpoint".into(),
            }],
            source: MessageSource::User,
        },
        101,
        Some(SurfaceOp::Append),
        vec![],
        "",
        false,
    )
    .unwrap();
    let mut reg1 = SessionProjectionRegistry::new();
    let cp = reg1.checkpoint(&log).unwrap();
    let cp_store = store.projection_checkpoints();
    cp_store.save_projection_checkpoint(&cp).await.unwrap();

    // Append tail event and persist full log.
    log.append(
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Completed,
        },
        102,
        None,
        vec![],
        "",
        false,
    )
    .unwrap();
    store
        .sessions()
        .append_events("s-cp", log.events())
        .await
        .unwrap();
    drop(store);

    // Reopen cleanly from disk and restore checkpoint.
    let reopened = SqliteStore::open(&db_path).unwrap();
    let loaded_cp = reopened
        .projection_checkpoints()
        .load_projection_checkpoint("s-cp")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded_cp, cp);
    assert_eq!(
        loaded_cp.schema_version,
        PROJECTION_CHECKPOINT_SCHEMA_VERSION
    );

    let loaded_events = reopened.sessions().load_events("s-cp").await.unwrap();
    let full_log = SessionLog::from_events("s-cp", loaded_events, 0).unwrap();
    let mut reg2 = SessionProjectionRegistry::new();
    reg2.restore_from_checkpoint(&loaded_cp).unwrap();
    assert_eq!(
        reg2.snapshot(&full_log).unwrap(),
        SessionProjectionRegistry::project(&full_log).unwrap()
    );

    // Corrupt JSON and session_id mismatch fail closed with CoreError::Checkpoint.
    reopened
        .db
        .write_sync(|conn| {
            conn.execute(
                "UPDATE projection_checkpoints SET checkpoint_json = '{not json' WHERE session_id = 's-cp'",
                [],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        reopened
            .projection_checkpoints()
            .load_projection_checkpoint("s-cp")
            .await
            .unwrap_err(),
        CoreError::Checkpoint(_)
    ));

    let wrong_sid = ProjectionCheckpoint {
        session_id: "other-session".into(),
        ..Default::default()
    };
    let wrong_json = serde_json::to_string(&wrong_sid).unwrap();
    reopened
        .db
        .write_sync(|conn| {
            conn.execute(
                "UPDATE projection_checkpoints SET checkpoint_json = ?1 WHERE session_id = 's-cp'",
                params![wrong_json],
            )
            .map_err(|e| CoreError::Storage(e.to_string()))?;
            Ok(())
        })
        .unwrap();
    assert!(matches!(
        reopened
            .projection_checkpoints()
            .load_projection_checkpoint("s-cp")
            .await
            .unwrap_err(),
        CoreError::Checkpoint(_)
    ));

    // Delete checkpoint idempotently.
    reopened
        .projection_checkpoints()
        .delete_projection_checkpoint("s-cp")
        .await
        .unwrap();
    assert!(reopened
        .projection_checkpoints()
        .load_projection_checkpoint("s-cp")
        .await
        .unwrap()
        .is_none());

    // Empty session_id rejected on save.
    let empty_cp = ProjectionCheckpoint {
        session_id: " ".into(),
        ..Default::default()
    };
    assert!(matches!(
        reopened
            .projection_checkpoints()
            .save_projection_checkpoint(&empty_cp)
            .await
            .unwrap_err(),
        CoreError::Checkpoint(_)
    ));
}

#[test]
fn v11_migrates_workflow_runs_and_reopens_uncheckpointed_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agistack.db");
    let mut db = Connection::open(&path).unwrap();
    crate::schema::init_schema(&mut db).unwrap();
    db.execute_batch(
        "DROP TABLE IF EXISTS workflow_decision_receipts;
         INSERT INTO workflow_runs VALUES ('run','workflow','session','running','[]',1);
         PRAGMA user_version = 10;
         PRAGMA wal_autocheckpoint = 0;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();

    crate::schema::init_schema(&mut db).unwrap();
    let version: i64 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, crate::schema::CURRENT_SCHEMA_VERSION);
    db.execute_batch(
        "INSERT INTO workflow_decision_receipts VALUES ('run','call','approved','[]');",
    )
    .unwrap();

    // Keep the writer open so the desktop preflight sees v10 on disk and the current schema in the WAL.
    let store = SqliteStore::open(&path).unwrap();
    let state = store.state();
    let mut run = state.load_workflow_runs(1).unwrap().pop().unwrap();
    assert_eq!(run.status, "running");
    assert!(state.insert_workflow_run(&run).is_err());
    let prior = run.clone();
    run.status = "completed".into();
    assert!(state.advance_workflow_run(&prior, &run).unwrap());
    assert!(!state.advance_workflow_run(&prior, &run).unwrap());
    assert_eq!(state.load_workflow_runs(1).unwrap()[0].status, "completed");
    let receipt_count = || {
        db.query_row(
            "SELECT count(*) FROM workflow_decision_receipts
             WHERE run_id='run' AND approval_call_id='call' AND status='approved'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(receipt_count(), 1);
    db.execute("DELETE FROM workflow_runs WHERE run_id='run'", [])
        .unwrap();
    assert_eq!(receipt_count(), 0);
}

#[test]
fn migrate_legacy_workspace_once_without_overwriting_scoped_settings() {
    const SCOPED: &str = "kv:default:agistack.dev-workspace:workspaces";
    for version in [5, 7] {
        for has_scoped in [false, true] {
            let mut db = rusqlite::Connection::open_in_memory().unwrap();
            if version == 7 {
                crate::schema::init_schema(&mut db).unwrap();
            } else {
                db.execute_batch(crate::schema::BASE_SCHEMA_V3_SQL).unwrap();
            }
            db.execute_batch(
                "PRAGMA application_id=0x41474953;
                INSERT INTO runtime_settings VALUES ('workspaces','{}',1);",
            )
            .unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
            if has_scoped {
                db.execute(
                    "INSERT INTO runtime_settings VALUES (?1,'null',2)",
                    [SCOPED],
                )
                .unwrap();
            }
            let read = |db: &rusqlite::Connection| {
                db.query_row(
                    "SELECT value_json FROM runtime_settings WHERE namespace=?1",
                    [SCOPED],
                    |r| r.get::<_, String>(0),
                )
            };
            crate::schema::init_schema(&mut db).unwrap();
            assert_eq!(read(&db).unwrap(), if has_scoped { "null" } else { "{}" });
            db.execute("DELETE FROM runtime_settings WHERE namespace=?1", [SCOPED])
                .unwrap();
            crate::schema::init_schema(&mut db).unwrap();
            assert!(matches!(
                read(&db),
                Err(rusqlite::Error::QueryReturnedNoRows)
            ));
        }
    }
}
