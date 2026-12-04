use agistack_adapters_postgres::{PgPool, PgSessionSurfaceStore};
use agistack_core::agent::session::{
    ContentBlock, MessageSource, SessionEventEnvelope, SessionEventPayload, SessionLog,
    SessionPersistencePort, SurfaceOp,
};
use sqlx::postgres::PgPoolOptions;

fn message(log: &mut SessionLog, label: &str) -> SessionEventEnvelope {
    log.append(
        SessionEventPayload::UserMessage {
            message_id: label.into(),
            source: MessageSource::User,
            content: vec![ContentBlock::Text { text: label.into() }],
        },
        10,
        Some(SurfaceOp::Append),
        vec![],
        "fixture-generation",
        false,
    )
    .unwrap()
}

async fn connection(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "explicit disposable postgres required"]
async fn scoped_postgres_serializes_tail_conflicts_and_replays_one_complete_batch() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("disposable test DSN");
    let first_pool = connection(&dsn).await;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&first_pool)
        .await
        .unwrap();
    assert_eq!(database, "agistack_session_surface_fixture");
    sqlx::raw_sql(include_str!("../sql/session_surface_v1.sql"))
        .execute(&first_pool)
        .await
        .unwrap();

    let second_pool = connection(&dsn).await;
    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&first_pool)
        .await
        .unwrap();
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&second_pool)
        .await
        .unwrap();
    assert_ne!(first_pid, second_pid);
    let a = PgSessionSurfaceStore::for_authorized_scope(first_pool.clone(), "t", "p", "a").unwrap();
    let b =
        PgSessionSurfaceStore::for_authorized_scope(second_pool.clone(), "t", "p", "a").unwrap();
    let mut log = SessionLog::new("s");
    let seed = message(&mut log, "seed");
    a.append_events("s", std::slice::from_ref(&seed))
        .await
        .unwrap();
    let a_head = a.load_events("s").await.unwrap();
    let b_head = b.load_events("s").await.unwrap();
    assert_eq!(a_head, b_head);
    let mut a_log = SessionLog::from_events("s", a_head, 0).unwrap();
    let mut b_log = SessionLog::from_events("s", b_head, 0).unwrap();
    let a_batch = [message(&mut a_log, "a1"), message(&mut a_log, "a2")];
    let b_batch = [message(&mut b_log, "b1"), message(&mut b_log, "b2")];
    assert_eq!((a_batch[0].seq, b_batch[0].seq), (1, 1));
    let (a_result, b_result) = tokio::join!(
        a.append_events("s", &a_batch),
        b.append_events("s", &b_batch)
    );
    let (winner, loser) = match (a_result, b_result) {
        (Ok(()), Err(loser)) => (a_batch, loser),
        (Err(loser), Ok(())) => (b_batch, loser),
        other => panic!("expected one committed batch: {other:?}"),
    };
    assert!(loser.to_string().contains("append conflict at sequence 1"));
    drop((a, b));
    first_pool.close().await;
    second_pool.close().await;

    let reopened_pool = connection(&dsn).await;
    let store =
        PgSessionSurfaceStore::for_authorized_scope(reopened_pool.clone(), "t", "p", "a").unwrap();
    let committed = store.load_events("s").await.unwrap();
    assert_eq!(committed, [vec![seed], winner.to_vec()].concat());
    let mut replay = SessionLog::from_events("s", committed, 0).unwrap();
    assert_eq!(replay.derive_messages().len(), 3);
    assert_eq!(replay.transcript_events().len(), 3);
    for (t, p, a) in [
        ("other", "p", "a"),
        ("t", "other", "a"),
        ("t", "p", "other"),
    ] {
        let other =
            PgSessionSurfaceStore::for_authorized_scope(reopened_pool.clone(), t, p, a).unwrap();
        assert!(other.load_events("s").await.unwrap().is_empty());
        assert!(other.list_session_ids().await.unwrap().is_empty());
        let mut independent = SessionLog::new("s");
        let independent_seed = message(&mut independent, "independent");
        other
            .append_events("s", std::slice::from_ref(&independent_seed))
            .await
            .unwrap();
        assert_eq!(other.load_events("s").await.unwrap(), [independent_seed]);
    }
    assert_eq!(store.load_events("s").await.unwrap().len(), 3);
    assert_eq!(store.list_session_ids().await.unwrap(), ["s"]);

    // Fail the second row inside the transaction, after the head update and
    // first row insert. The entire batch, including the head update, must roll back.
    sqlx::query(
        "ALTER TABLE public.agistack_session_surface_events_v1
         ADD CONSTRAINT fixture_reject_seq_four CHECK (seq <> 4)",
    )
    .execute(&reopened_pool)
    .await
    .unwrap();
    let third = message(&mut replay, "before-failure");
    let fourth = message(&mut replay, "injected-failure");
    assert_eq!((third.seq, fourth.seq), (3, 4));
    assert!(store
        .append_events("s", &[third.clone(), fourth])
        .await
        .unwrap_err()
        .to_string()
        .contains("fixture_reject_seq_four"));
    assert_eq!(store.load_events("s").await.unwrap().len(), 3);
    store.append_events("s", &[third]).await.unwrap();
    assert_eq!(store.load_events("s").await.unwrap().len(), 4);
}
