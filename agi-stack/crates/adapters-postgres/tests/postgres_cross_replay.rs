use std::{path::Path, process::Command};

use agistack_adapters_postgres::PgSessionSurfaceStore;
use agistack_core::agent::session::{
    SessionEventEnvelope, SessionEventPayload, SessionLog, SessionPersistencePort, SurfaceOp,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;

#[derive(Deserialize)]
struct FixtureRow {
    rust_seq: u64,
    event_time_us: u64,
    rust_payload: SessionEventPayload,
    surface_op: SurfaceOp,
}

fn fixture_events() -> Vec<SessionEventEnvelope> {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/session-replace-replay-v1.json"
    ))
    .unwrap();
    let mut fixture: Vec<FixtureRow> = serde_json::from_value(fixture["events"].clone()).unwrap();
    fixture.sort_by_key(|row| row.rust_seq);
    fixture
        .into_iter()
        .map(|row| SessionEventEnvelope {
            seq: row.rust_seq,
            timestamp_ms: row.event_time_us / 1000,
            ignorable: false,
            surface_op: Some(row.surface_op),
            source_event_seqs: vec![],
            generation_digest: "cross-replay-fixture".into(),
            payload: row.rust_payload,
        })
        .collect()
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL fixture and a Python environment with asyncpg"]
async fn rust_persists_and_python_replays_the_same_scoped_prefix() {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("disposable test DSN"))
        .await
        .unwrap();
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(database, "agistack_cross_replay_fixture");
    sqlx::raw_sql(include_str!("../sql/session_surface_v1.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let mut seed = fixture_events();
    let unknown = SessionEventEnvelope {
        seq: seed.len() as u64,
        timestamp_ms: 2,
        ignorable: true,
        surface_op: None,
        source_event_seqs: vec![2],
        generation_digest: "cross-replay-fixture".into(),
        payload: SessionEventPayload::Unknown {
            event_type: "fixture_annotation".into(),
            raw: json!({"tag": "non-surface"}),
        },
    };
    seed.push(unknown);
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/session-future-event-v1.json"
    ))
    .unwrap();
    let mut future = fixture["events"][1].clone();
    future["seq"] = json!(seed.len());
    seed.push(serde_json::from_value(future.clone()).unwrap());
    for (tenant, project, account, len) in [
        ("t", "p", "a", seed.len()),
        ("b", "p", "a", 1),
        ("t", "b", "a", 1),
        ("t", "p", "b", 1),
    ] {
        let store =
            PgSessionSurfaceStore::for_authorized_scope(pool.clone(), tenant, project, account)
                .unwrap();
        store
            .append_events("same-session", &seed[..len])
            .await
            .unwrap();
    }
    let store = PgSessionSurfaceStore::for_authorized_scope(pool.clone(), "t", "p", "a").unwrap();
    store
        .append_events("corrupt-head", &seed[..1])
        .await
        .unwrap();
    sqlx::query(
        "UPDATE public.agistack_session_surface_heads_v1 SET next_seq = 2
         WHERE tenant_id='t' AND project_id='p' AND account_id='a' AND session_id='corrupt-head'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut required = seed[seed.len() - 2].clone();
    required.seq = 0;
    required.ignorable = false;
    required.source_event_seqs.clear();
    store
        .append_events("unknown-required", &[required])
        .await
        .unwrap();

    store.append_events("oversized", &seed[..1]).await.unwrap();
    sqlx::query(
        "UPDATE public.agistack_session_surface_events_v1
         SET envelope_json = envelope_json || jsonb_build_object('padding', repeat('x', 8388608))
         WHERE tenant_id='t' AND project_id='p' AND account_id='a' AND session_id='oversized'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let actual_db_read = store.load_events("same-session").await.unwrap();
    assert_eq!(actual_db_read, seed);
    assert_eq!(
        serde_json::to_value(actual_db_read.last().unwrap()).unwrap(),
        future
    );
    let mut replay = SessionLog::from_events("same-session", actual_db_read, 0).unwrap();
    let mut prefix = SessionLog::from_events("same-session", seed[..3].to_vec(), 0).unwrap();
    let prior = prefix.derive_messages();
    let expected = json!({
        "active": replay.surface().nodes(),
        "transcript": replay.transcript_events(),
        "result_call_id": prior[2].call_id,
        "assistant_tool_calls": prior[1].tool_calls,
        "summary_content": replay.derive_messages()[1].content,
        "future": future,
    });
    pool.close().await;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let interpreter = std::env::var_os("AGISTACK_CROSS_REPLAY_PYTHON").expect("Python path");
    let result = Command::new(interpreter)
        .current_dir(&root)
        .env("PYTHONPATH", ".:sdk/memstack-plugin-sdk/src")
        .arg("agi-stack/crates/adapters-postgres/tests/python_postgres_cross_replay.py")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "Python fixture failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let actual: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(actual, expected);
}
