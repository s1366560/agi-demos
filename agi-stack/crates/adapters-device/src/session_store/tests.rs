use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventPayload, SessionLog, SurfaceOp,
};
use futures::executor::block_on;

use super::*;

struct TemporaryDb(PathBuf);

impl TemporaryDb {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("agistack-session-{}.sqlite", uuid::Uuid::new_v4())))
    }
}

impl Drop for TemporaryDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn message(log: &mut SessionLog, label: &str) -> SessionEventEnvelope {
    log.append(
        SessionEventPayload::UserMessage {
            message_id: label.into(),
            content: vec![ContentBlock::Text { text: label.into() }],
            source: MessageSource::User,
        },
        10,
        Some(SurfaceOp::Append),
        vec![],
        "test-generation",
        false,
    )
    .unwrap()
}

#[test]
fn independent_writers_race_same_tail_and_reopen_one_whole_batch() {
    let db = TemporaryDb::new();
    let writer_a = SqliteSessionPersistence::open(&db.0).unwrap();
    let writer_b = SqliteSessionPersistence::open(&db.0).unwrap();
    let seed = message(&mut SessionLog::new("s"), "seed");
    block_on(writer_a.append_events("s", std::slice::from_ref(&seed))).unwrap();

    let barrier = Arc::new(Barrier::new(2));
    let run = |store: SqliteSessionPersistence, label: &'static str, barrier: Arc<Barrier>| {
        thread::spawn(move || {
            let current = block_on(store.load_events("s")).unwrap();
            let mut log = SessionLog::from_events("s", current, 0).unwrap();
            let a = message(&mut log, &format!("{label}:1"));
            let b = message(&mut log, &format!("{label}:2"));
            assert_eq!((a.seq, b.seq), (1, 2));
            let batch = [a, b];
            barrier.wait();
            let result = block_on(store.append_events("s", &batch));
            (batch, result)
        })
    };
    let a = run(writer_a, "a", barrier.clone());
    let b = run(writer_b, "b", barrier);
    let (a, a_result) = a.join().unwrap();
    let (b, b_result) = b.join().unwrap();
    let (winner, loser) = match (a_result, b_result) {
        (Ok(()), Err(loser)) => (a, loser),
        (Err(loser), Ok(())) => (b, loser),
        other => panic!("expected exactly one committed batch: {other:?}"),
    };
    assert!(matches!(loser, CoreError::Storage(message)
        if message.contains("append conflict: expected next sequence 3, supplied 1")));
    let reopened = SqliteSessionPersistence::open(&db.0).unwrap();
    let events = block_on(reopened.load_events("s")).unwrap();
    assert_eq!(events, [vec![seed], winner.to_vec()].concat());
    let mut replay = SessionLog::from_events("s", events, 0).unwrap();
    assert_eq!(replay.derive_messages().len(), 3);
    assert_eq!(replay.transcript_events().len(), 3);
}

#[test]
fn does_not_touch_host_version_and_rejects_gaps_without_persisting() {
    let db = TemporaryDb::new();
    let setup = Connection::open(&db.0).unwrap();
    setup.pragma_update(None, "user_version", 30).unwrap();
    setup
        .execute("CREATE TABLE host_fixture (id INTEGER)", [])
        .unwrap();
    setup
        .execute("INSERT INTO host_fixture VALUES (7)", [])
        .unwrap();
    let store = SqliteSessionPersistence::open(&db.0).unwrap();
    let first = message(&mut SessionLog::new("s"), "first");
    let mut gap = first.clone();
    gap.seq = 2;
    let error = block_on(store.append_events("s", &[first.clone(), gap.clone()])).unwrap_err();
    assert!(error.to_string().contains("batch is not contiguous"));
    assert!(block_on(store.append_events("s", &[gap]))
        .unwrap_err()
        .to_string()
        .contains("expected next sequence 0"));
    assert!(block_on(store.list_session_ids()).unwrap().is_empty());
    block_on(store.append_events("s", &[first])).unwrap();
    assert!(block_on(store.load_events("different-session"))
        .unwrap()
        .is_empty());
    let version: i64 = setup
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 30);
    let id: i64 = setup
        .query_row("SELECT id FROM host_fixture", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id, 7);
}

#[test]
fn rolls_back_when_sqlite_rejects_a_later_insert_in_the_batch() {
    let db = TemporaryDb::new();
    let store = SqliteSessionPersistence::open(&db.0).unwrap();
    let setup = Connection::open(&db.0).unwrap();
    setup
        .execute_batch(
            "CREATE TRIGGER fail_second_insert
         BEFORE INSERT ON agistack_session_surface_v1
         WHEN NEW.seq = 1 BEGIN SELECT RAISE(ABORT, 'injected test failure'); END;",
        )
        .unwrap();
    let mut log = SessionLog::new("s");
    let first = message(&mut log, "first");
    let second = message(&mut log, "second");
    assert!(block_on(store.append_events("s", &[first, second]))
        .unwrap_err()
        .to_string()
        .contains("injected test failure"));
    drop(store);
    let reopened = SqliteSessionPersistence::open(&db.0).unwrap();
    assert!(block_on(reopened.load_events("s")).unwrap().is_empty());
}
