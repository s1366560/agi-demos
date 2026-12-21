//! Regression tests for zero-sidecar WAL preflight (`?immutable=1` + pure
//! read-only `-wal` scanning), crashed AGI dirty-WAL recovery, and tightened
//! fail-closed `validate_existing_db` rules.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionHeader, SessionLog,
    SessionPersistencePort, SurfaceOp,
};
use rusqlite::{Connection, OpenFlags};

use crate::schema::{AGISTACK_APPLICATION_ID, CURRENT_SCHEMA_VERSION};
use crate::SqliteStore;

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn assert_rejected_zero_sidecars_and_unchanged(path: &Path, expected_substr: &str) {
    let before = std::fs::read(path).unwrap();
    let wal = sibling(path, "-wal");
    let shm = sibling(path, "-shm");
    assert!(!wal.exists(), "precondition: -wal must not exist");
    assert!(!shm.exists(), "precondition: -shm must not exist");

    let err = SqliteStore::open(path)
        .err()
        .expect("foreign/incompatible database must fail closed");
    assert!(
        err.to_string().contains(expected_substr),
        "expected error containing '{expected_substr}', got: {err}"
    );
    assert_eq!(
        std::fs::read(path).unwrap(),
        before,
        "base database bytes must remain byte-for-byte identical"
    );
    assert!(
        !wal.exists(),
        "rejected database must not leak -wal sidecar"
    );
    assert!(
        !shm.exists(),
        "rejected database must not leak -shm sidecar"
    );
}

#[test]
fn cleanly_closed_wal_foreign_db_and_special_uri_names_rejected_with_zero_sidecars() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Cleanly closed WAL-mode foreign DB (application_id = 0, header bytes 18..20 == [2, 2]).
    let clean_wal = dir.path().join("my.foreign.wal.db");
    {
        let conn = Connection::open(&clean_wal).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE foreign_notes (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO foreign_notes VALUES (1, 'keep untouched');",
        )
        .unwrap();
    }
    let header_bytes = std::fs::read(&clean_wal).unwrap();
    assert_eq!(
        &header_bytes[18..20],
        &[2u8, 2u8],
        "cleanly closed WAL DB should have WAL format version bytes [2, 2]"
    );
    assert_rejected_zero_sidecars_and_unchanged(&clean_wal, "foreign_notes");

    // 2. Special URI characters (`#`, `?`, `%`, space) in cleanly closed WAL foreign DB path.
    let special_wal = dir.path().join("wal #1?50% notes.db");
    {
        let conn = Connection::open(&special_wal).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE foreign_special (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&special_wal, "foreign_special");
}

#[test]
fn dirty_wal_foreign_dbs_and_hidden_wal_headers_rejected_with_zero_shm_created() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Dirty WAL foreign DB (base has 0 tables, foreign_notes only in uncheckpointed -wal, no -shm).
    let live_a = dir.path().join("live_a.db");
    let copy_a = dir.path().join("dirty_foreign_empty_base.db");
    {
        let conn = Connection::open(&live_a).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE foreign_notes (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO foreign_notes VALUES (1, 'uncheckpointed');",
        )
        .unwrap();
        std::fs::copy(&live_a, &copy_a).unwrap();
        std::fs::copy(sibling(&live_a, "-wal"), sibling(&copy_a, "-wal")).unwrap();
    }
    assert!(sibling(&copy_a, "-wal").metadata().unwrap().len() > 0);
    assert!(!sibling(&copy_a, "-shm").exists());
    let before_a_db = std::fs::read(&copy_a).unwrap();
    let before_a_wal = std::fs::read(sibling(&copy_a, "-wal")).unwrap();
    assert!(SqliteStore::open(&copy_a).is_err());
    assert!(
        !sibling(&copy_a, "-shm").exists(),
        "dirty foreign WAL without -shm must not create -shm"
    );
    assert_eq!(std::fs::read(&copy_a).unwrap(), before_a_db);
    assert_eq!(
        std::fs::read(sibling(&copy_a, "-wal")).unwrap(),
        before_a_wal
    );

    // 2. Dirty WAL foreign DB where foreign_notes is already checkpointed into base + active -wal, no -shm.
    let live_b = dir.path().join("live_b.db");
    let copy_b = dir.path().join("dirty_foreign_base_table.db");
    {
        let conn = Connection::open(&live_b).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE foreign_notes (id INTEGER PRIMARY KEY, v TEXT);
             PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO foreign_notes VALUES (2, 'dirty tail');",
        )
        .unwrap();
        std::fs::copy(&live_b, &copy_b).unwrap();
        std::fs::copy(sibling(&live_b, "-wal"), sibling(&copy_b, "-wal")).unwrap();
    }
    let before_b_db = std::fs::read(&copy_b).unwrap();
    let before_b_wal = std::fs::read(sibling(&copy_b, "-wal")).unwrap();
    let err_b = SqliteStore::open(&copy_b).err().unwrap();
    assert!(err_b.to_string().contains("foreign_notes"), "got {err_b}");
    assert!(!sibling(&copy_b, "-shm").exists());
    assert_eq!(std::fs::read(&copy_b).unwrap(), before_b_db);
    assert_eq!(
        std::fs::read(sibling(&copy_b, "-wal")).unwrap(),
        before_b_wal
    );

    // 3. Base DB has application_id = 0 + session_headers, but uncheckpointed -wal sets
    //    foreign application_id = 0x12345678 (no -shm).
    let live_c = dir.path().join("live_c.db");
    let copy_c = dir.path().join("hidden_wal_app_id.db");
    {
        let conn = Connection::open(&live_c).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE session_headers (session_id TEXT PRIMARY KEY);
             PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA application_id = 0x12345678;",
        )
        .unwrap();
        std::fs::copy(&live_c, &copy_c).unwrap();
        std::fs::copy(sibling(&live_c, "-wal"), sibling(&copy_c, "-wal")).unwrap();
    }
    let before_c_db = std::fs::read(&copy_c).unwrap();
    assert_eq!(&before_c_db[68..72], &0u32.to_be_bytes());
    let before_c_wal = std::fs::read(sibling(&copy_c, "-wal")).unwrap();
    let err_c = SqliteStore::open(&copy_c).err().unwrap();
    assert!(
        err_c.to_string().contains("12345678"),
        "expected WAL application_id error, got {err_c}"
    );
    assert!(!sibling(&copy_c, "-shm").exists());
    assert_eq!(std::fs::read(&copy_c).unwrap(), before_c_db);
    assert_eq!(
        std::fs::read(sibling(&copy_c, "-wal")).unwrap(),
        before_c_wal
    );

    // 4. Base DB has application_id = 0 + session_headers, but uncheckpointed -wal sets
    //    unsupported user_version = 99 (no -shm).
    let live_d = dir.path().join("live_d.db");
    let copy_d = dir.path().join("hidden_wal_user_ver.db");
    {
        let conn = Connection::open(&live_d).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE session_headers (session_id TEXT PRIMARY KEY);
             PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA user_version = 99;",
        )
        .unwrap();
        std::fs::copy(&live_d, &copy_d).unwrap();
        std::fs::copy(sibling(&live_d, "-wal"), sibling(&copy_d, "-wal")).unwrap();
    }
    let before_d_db = std::fs::read(&copy_d).unwrap();
    let before_d_wal = std::fs::read(sibling(&copy_d, "-wal")).unwrap();
    let err_d = SqliteStore::open(&copy_d).err().unwrap();
    assert!(
        err_d.to_string().contains("user_version"),
        "expected WAL user_version error, got {err_d}"
    );
    assert!(!sibling(&copy_d, "-shm").exists());
    assert_eq!(std::fs::read(&copy_d).unwrap(), before_d_db);
    assert_eq!(
        std::fs::read(sibling(&copy_d, "-wal")).unwrap(),
        before_d_wal
    );

    // 5. Dirty WAL foreign DB where `-shm` already exists and foreign table is only in `-wal`.
    let live_e = dir.path().join("live_e_with_shm.db");
    {
        let conn = Connection::open(&live_e).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE foreign_in_wal_only (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
        assert!(sibling(&live_e, "-wal").metadata().unwrap().len() > 0);
        assert!(sibling(&live_e, "-shm").exists());
        let err_e = SqliteStore::open(&live_e).err().unwrap();
        assert!(
            err_e.to_string().contains("foreign_in_wal_only"),
            "expected foreign table rejection through existing WAL+SHM, got {err_e}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legitimate_crashed_agi_db_with_dirty_wal_and_no_shm_recovers_cleanly() {
    let dir = tempfile::tempdir().unwrap();

    // Case A: Freshly created AGI DB that crashed BEFORE first checkpoint (base has 0 tables,
    // WAL has committed AGISTACK_APPLICATION_ID + v5 schema + session events, no -shm).
    let live_fresh = dir.path().join("agi_fresh_live.db");
    let crashed_fresh = dir.path().join("agi_fresh_crashed.db");
    {
        let store = SqliteStore::open(&live_fresh).unwrap();
        store
            .sessions()
            .write_header(&SessionHeader {
                visibility: Default::default(),
                session_id: "s-fresh".into(),
                tenant_id: "default".into(),
                format_version: 3,
                parent_session_id: None,
                inherited_event_count: 0,
                agent_preset: None,
                title: Some("Fresh Crash".into()),
                workspace_root: None,
                workspace_binding: None,
                pinned: false,
                archived: false,
                created_at_ms: 10,
                updated_at_ms: 10,
            })
            .await
            .unwrap();
        let mut log = SessionLog::new("s-fresh");
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "m1".into(),
                content: vec![ContentBlock::Text {
                    text: "survived crash".into(),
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
        store
            .sessions()
            .append_events("s-fresh", log.events())
            .await
            .unwrap();

        // Snapshot base + -wal while open (simulating crash without -shm).
        std::fs::copy(&live_fresh, &crashed_fresh).unwrap();
        std::fs::copy(
            sibling(&live_fresh, "-wal"),
            sibling(&crashed_fresh, "-wal"),
        )
        .unwrap();
    }
    assert!(sibling(&crashed_fresh, "-wal").metadata().unwrap().len() > 0);
    assert!(!sibling(&crashed_fresh, "-shm").exists());

    let recovered = SqliteStore::open(&crashed_fresh).unwrap();
    let evs = recovered.sessions().load_events("s-fresh").await.unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(
        recovered
            .sessions()
            .read_header("s-fresh")
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Fresh Crash")
    );

    // Case B: Already-checkpointed AGI DB that received uncheckpointed writes and crashed without -shm.
    let live_ckpt = dir.path().join("agi_ckpt_live.db");
    let crashed_ckpt = dir.path().join("agi_ckpt_crashed.db");
    {
        let store = SqliteStore::open(&live_ckpt).unwrap();
        store.state().save_setting("baseline", "\"v1\"", 1).unwrap();
    } // clean close checkpoints schema + application_id into base .db
    {
        let store = SqliteStore::open(&live_ckpt).unwrap();
        store
            .state()
            .save_setting("dirty_after_ckpt", "\"v2\"", 2)
            .unwrap();
        std::fs::copy(&live_ckpt, &crashed_ckpt).unwrap();
        std::fs::copy(sibling(&live_ckpt, "-wal"), sibling(&crashed_ckpt, "-wal")).unwrap();
    }
    assert!(sibling(&crashed_ckpt, "-wal").metadata().unwrap().len() > 0);
    assert!(!sibling(&crashed_ckpt, "-shm").exists());

    let recovered_b = SqliteStore::open(&crashed_ckpt).unwrap();
    assert_eq!(
        recovered_b
            .state()
            .get_setting("dirty_after_ckpt")
            .unwrap()
            .unwrap()
            .value_json,
        "\"v2\""
    );
}

#[test]
fn validate_existing_db_rejects_empty_versioned_view_only_and_standalone_table_dbs() {
    let dir = tempfile::tempdir().unwrap();

    // 1. app_id == 0, user_version == 5, empty tables -> fail closed, byte-identical, zero sidecars.
    let empty_v5 = dir.path().join("empty_v5.db");
    {
        let conn = Connection::open(&empty_v5).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))
            .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&empty_v5, "user_version");

    // 2. app_id == AGISTACK_APPLICATION_ID, user_version == 5, empty tables -> fail closed before RW.
    let agi_empty_v5 = dir.path().join("agi_empty_v5.db");
    {
        let conn = Connection::open(&agi_empty_v5).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA application_id = 0x{AGISTACK_APPLICATION_ID:08X};
             PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"
        ))
        .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&agi_empty_v5, "session_headers");

    // 3. app_id == 0, user_version == 0, foreign VIEW only (no tables) -> fail closed.
    let view_only = dir.path().join("view_only.db");
    {
        let conn = Connection::open(&view_only).unwrap();
        conn.execute_batch("CREATE VIEW foreign_view AS SELECT 1 AS x;")
            .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&view_only, "view:foreign_view");

    // 4. app_id == 0, user_version == 0, standalone foreign `schedules` table (no session_headers).
    let standalone_schedules = dir.path().join("standalone_schedules.db");
    {
        let conn = Connection::open(&standalone_schedules).unwrap();
        conn.execute_batch("CREATE TABLE schedules (id INTEGER PRIMARY KEY, cron TEXT);")
            .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&standalone_schedules, "session_headers");

    // 5. app_id == 0, user_version == 0, standalone foreign `memories` table (no session_headers).
    let standalone_memories = dir.path().join("standalone_memories.db");
    {
        let conn = Connection::open(&standalone_memories).unwrap();
        conn.execute_batch("CREATE TABLE memories (id INTEGER PRIMARY KEY, note TEXT);")
            .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&standalone_memories, "session_headers");

    // 6. app_id == 0, user_version == 0, legal foreign `sqlite3_notes` table must not be hidden
    //    by an unescaped `_` wildcard in `NOT LIKE 'sqlite_%'`.
    let sqlite3_notes = dir.path().join("sqlite3_notes.db");
    {
        let conn = Connection::open(&sqlite3_notes).unwrap();
        conn.execute_batch(
            "CREATE TABLE sqlite3_notes (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO sqlite3_notes VALUES (1, 'do not overwrite');",
        )
        .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&sqlite3_notes, "sqlite3_notes");

    // 7. app_id == 0, user_version == 0, legal foreign `sqlite3_view` view must also be caught.
    let sqlite3_view = dir.path().join("sqlite3_view.db");
    {
        let conn = Connection::open(&sqlite3_view).unwrap();
        conn.execute_batch("CREATE VIEW sqlite3_view AS SELECT 1 AS x;")
            .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&sqlite3_view, "view:sqlite3_view");

    // 8. app_id == 0, user_version == 0, cleanly closed WAL DB with `sqlite3_migrations` table.
    let sqlite3_wal = dir.path().join("sqlite3_migrations_wal.db");
    {
        let conn = Connection::open(&sqlite3_wal).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sqlite3_migrations (version INTEGER PRIMARY KEY);",
        )
        .unwrap();
    }
    assert_rejected_zero_sidecars_and_unchanged(&sqlite3_wal, "sqlite3_migrations");
}

fn wal_checksum_test(data: &[u8], big_endian_words: bool, init: (u32, u32)) -> (u32, u32) {
    let (mut s0, mut s1) = init;
    for chunk in data.as_chunks::<8>().0 {
        let (x0, x1) = if big_endian_words {
            (
                u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            )
        } else {
            (
                u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            )
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

fn extract_latest_committed_wal_page1(wal_bytes: &[u8]) -> Vec<u8> {
    assert!(wal_bytes.len() >= 32, "WAL file too short");
    let magic = u32::from_be_bytes([wal_bytes[0], wal_bytes[1], wal_bytes[2], wal_bytes[3]]);
    let big_endian_words = match magic {
        0x377f_0682 => false,
        0x377f_0683 => true,
        other => panic!("unexpected WAL magic: 0x{other:08X}"),
    };
    let raw_page_size =
        u32::from_be_bytes([wal_bytes[8], wal_bytes[9], wal_bytes[10], wal_bytes[11]]);
    let page_size = if raw_page_size == 1 {
        65_536usize
    } else {
        raw_page_size as usize
    };
    let header_salt = &wal_bytes[16..24];
    let mut running = wal_checksum_test(&wal_bytes[0..24], big_endian_words, (0, 0));
    let expected_hdr = (
        u32::from_be_bytes([wal_bytes[24], wal_bytes[25], wal_bytes[26], wal_bytes[27]]),
        u32::from_be_bytes([wal_bytes[28], wal_bytes[29], wal_bytes[30], wal_bytes[31]]),
    );
    assert_eq!(running, expected_hdr, "WAL header checksum mismatch");

    let frame_len = 24 + page_size;
    let mut offset = 32usize;
    let mut pending: Option<Vec<u8>> = None;
    let mut committed: Option<Vec<u8>> = None;
    while offset + frame_len <= wal_bytes.len() {
        let frame = &wal_bytes[offset..offset + frame_len];
        offset += frame_len;
        if &frame[8..16] != header_salt {
            break;
        }
        let c1 = wal_checksum_test(&frame[0..8], big_endian_words, running);
        let c2 = wal_checksum_test(&frame[24..], big_endian_words, c1);
        let expected = (
            u32::from_be_bytes([frame[16], frame[17], frame[18], frame[19]]),
            u32::from_be_bytes([frame[20], frame[21], frame[22], frame[23]]),
        );
        if c2 != expected {
            break;
        }
        running = c2;
        let page_number = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
        let db_size_after_commit = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]);
        if page_number == 1 {
            pending = Some(frame[24..].to_vec());
        }
        if db_size_after_commit > 0 {
            if let Some(p1) = pending.take() {
                committed = Some(p1);
            }
        }
    }
    committed.expect("WAL must contain at least one committed page 1 frame")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_checkpoint_crashed_agi_v5_and_live_wal_shm_open_recover_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let live_db = dir.path().join("agi_v5_live.db");
    let crashed_db = dir.path().join("agi_v5_mid_checkpoint_crashed.db");

    {
        let live_store = SqliteStore::open(&live_db).unwrap();
        live_store
            .sessions()
            .write_header(&SessionHeader {
                visibility: Default::default(),
                session_id: "s-mid-ckpt".into(),
                tenant_id: "tenant-alpha".into(),
                format_version: 3,
                parent_session_id: None,
                inherited_event_count: 0,
                agent_preset: None,
                title: Some("Mid-Checkpoint Crash Recovery".into()),
                workspace_root: None,
                workspace_binding: None,
                pinned: true,
                archived: false,
                created_at_ms: 100,
                updated_at_ms: 200,
            })
            .await
            .unwrap();
        let mut log = SessionLog::new("s-mid-ckpt");
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "msg-1".into(),
                content: vec![ContentBlock::Text {
                    text: "survives mid-checkpoint crash".into(),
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
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "msg-2".into(),
                content: vec![ContentBlock::Text {
                    text: "second durable event".into(),
                }],
                source: MessageSource::User,
            },
            102,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
        live_store
            .sessions()
            .append_events("s-mid-ckpt", log.events())
            .await
            .unwrap();
        live_store
            .state()
            .save_setting("ckpt_marker", "\"preserved\"", 200)
            .unwrap();

        assert!(sibling(&live_db, "-wal").metadata().unwrap().len() > 0);
        assert!(sibling(&live_db, "-shm").exists());

        // 1. Live WAL+SHM open while another SqliteStore actively holds `-wal` + `-shm`:
        //    must use proper WAL locking (never `?immutable=1`) and read WAL-merged data.
        let concurrent_store = SqliteStore::open(&live_db).unwrap();
        assert_eq!(
            concurrent_store
                .sessions()
                .read_header("s-mid-ckpt")
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Mid-Checkpoint Crash Recovery")
        );
        assert_eq!(
            concurrent_store
                .sessions()
                .load_events("s-mid-ckpt")
                .await
                .unwrap()
                .len(),
            2
        );
        drop(concurrent_store);

        // Snapshot pre-checkpoint base `.db` + full `-wal` (NO `-shm`).
        std::fs::copy(&live_db, &crashed_db).unwrap();
        std::fs::copy(sibling(&live_db, "-wal"), sibling(&crashed_db, "-wal")).unwrap();
    }

    // Extract committed WAL page 1 and verify it is a multi-page interior `sqlite_master`
    // root (`0x05`) carrying AGI Stack v5 header metadata.
    let wal_bytes = std::fs::read(sibling(&crashed_db, "-wal")).unwrap();
    let page1 = extract_latest_committed_wal_page1(&wal_bytes);
    assert_eq!(page1.len(), 4096);
    assert_eq!(&page1[0..16], b"SQLite format 3\0");
    assert_eq!(
        u32::from_be_bytes([page1[68], page1[69], page1[70], page1[71]]),
        AGISTACK_APPLICATION_ID
    );
    assert_eq!(
        i64::from(i32::from_be_bytes([
            page1[60], page1[61], page1[62], page1[63]
        ])),
        CURRENT_SCHEMA_VERSION
    );
    assert_eq!(
        page1[100], 0x05,
        "AGI Stack v5 page 1 must be an interior table B-tree page (0x05)"
    );

    // Simulate a mid-checkpoint crash right after SQLite copied page 1 to `.db`
    // while `sqlite_master` leaf pages remain only in `-wal` (and no `-shm` exists).
    let mut base_bytes = std::fs::read(&crashed_db).unwrap();
    assert!(
        base_bytes.len() >= page1.len(),
        "base .db must hold at least page 1"
    );
    base_bytes[..page1.len()].copy_from_slice(&page1);
    std::fs::write(&crashed_db, &base_bytes).unwrap();
    assert!(!sibling(&crashed_db, "-shm").exists());

    // Confirm this exact mid-checkpoint fixture genuinely fails `?immutable=1` inspection
    // (because `sqlite_master` leaf pages are still only in `-wal`).
    {
        let imm_uri = format!("file://{}?immutable=1", crashed_db.display());
        let imm_conn = Connection::open_with_flags(
            &imm_uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let probe_res: rusqlite::Result<Vec<String>> = imm_conn
            .prepare("SELECT name FROM sqlite_master")
            .and_then(|mut stmt| {
                stmt.query_map([], |r| r.get::<_, String>(0))
                    .and_then(|rows| rows.collect())
            });
        assert!(
            probe_res.is_err(),
            "mid-checkpoint fixture must fail ?immutable=1 sqlite_master traversal"
        );
    }
    assert!(!sibling(&crashed_db, "-shm").exists());

    // 2. `SqliteStore::open` must recover the mid-checkpoint crashed AGI v5 DB cleanly
    //    with 100% of persisted sessions, events, and settings intact.
    let recovered = SqliteStore::open(&crashed_db).unwrap();
    let header = recovered
        .sessions()
        .read_header("s-mid-ckpt")
        .unwrap()
        .expect("session header must survive mid-checkpoint crash");
    assert_eq!(header.tenant_id, "tenant-alpha");
    assert_eq!(
        header.title.as_deref(),
        Some("Mid-Checkpoint Crash Recovery")
    );
    assert!(header.pinned);

    let events = recovered
        .sessions()
        .load_events("s-mid-ckpt")
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    match &events[0].payload {
        SessionEventPayload::UserMessage { content, .. } => {
            assert_eq!(
                content,
                &vec![ContentBlock::Text {
                    text: "survives mid-checkpoint crash".into()
                }]
            );
        }
        other => panic!("unexpected first event payload: {other:?}"),
    }
    match &events[1].payload {
        SessionEventPayload::UserMessage { content, .. } => {
            assert_eq!(
                content,
                &vec![ContentBlock::Text {
                    text: "second durable event".into()
                }]
            );
        }
        other => panic!("unexpected second event payload: {other:?}"),
    }
    assert_eq!(
        recovered
            .state()
            .get_setting("ckpt_marker")
            .unwrap()
            .unwrap()
            .value_json,
        "\"preserved\""
    );
    drop(recovered);

    let check_conn = Connection::open(&crashed_db).unwrap();
    let integrity: String = check_conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}

#[test]
fn session_append_waits_for_an_independent_writer_in_wal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.db");
    let store = crate::SqliteStore::open(&path).unwrap().sessions();
    let mut log = SessionLog::new("delegation");
    let event = SessionEventPayload::TurnStart { turn: 1 };
    log.append(event, 1, None, vec![], "", false).unwrap();

    // Simulate a concurrent inbox update on the same file. A deferred
    // transaction would read an old snapshot and fail the lock upgrade.
    let writer = Connection::open(path).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE inbox(id INTEGER PRIMARY KEY);
            BEGIN IMMEDIATE; INSERT INTO inbox(id) VALUES (1);",
        )
        .unwrap();
    let commit = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        writer.execute_batch("COMMIT").unwrap();
    });
    let result = futures::executor::block_on(store.append_events("delegation", log.events()));
    commit.join().unwrap();
    result.unwrap();
    let persisted = futures::executor::block_on(store.load_events("delegation")).unwrap();
    assert_eq!(persisted, log.events());
}
