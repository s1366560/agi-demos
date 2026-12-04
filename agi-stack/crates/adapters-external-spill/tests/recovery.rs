use std::time::{SystemTime, UNIX_EPOCH};

use agistack_adapters_external_spill::{AuthorizedSpillSession, ExternalSpillStore};
use agistack_adapters_postgres::{
    PgPool, PgSessionSurfaceStore, PgSpillReservations, ReservationState,
};
use agistack_adapters_s3::{connect, prepared_spill_objects::PreparedSpillObjects, S3ObjectStore};
use agistack_core::agent::{
    session::{
        ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionLog,
        SessionPersistencePort, SurfaceOp, ToolCallSpec,
    },
    spill::SpillStorePort,
    spill_projection::{spill_tool_result, ToolResultSpillRequest},
};
use agistack_core::{ports::ObjectStore, CoreError, CoreResult};
use async_trait::async_trait;
use sqlx::postgres::PgPoolOptions;

struct RejectedAppend;

#[async_trait]
impl SessionPersistencePort for RejectedAppend {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        Err(CoreError::Storage("fixture refused journal append".into()))
    }

    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        unreachable!("the scenario only appends to this stub")
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        unreachable!("the scenario only appends to this stub")
    }
}

fn store(pool: &PgPool, bucket: &S3ObjectStore, session: &str) -> ExternalSpillStore {
    ExternalSpillStore::bind_authorized_session(
        pool.clone(),
        bucket.clone(),
        AuthorizedSpillSession {
            tenant: "t",
            project: "p",
            account: "a",
            session,
            storage_namespace: "fixture",
            byte_budget: 128,
        },
    )
    .unwrap()
}

fn initial_log(session: &str, text: &str) -> SessionLog {
    let mut log = SessionLog::new(session);
    for payload in [
        SessionEventPayload::AssistantMessage {
            turn: 1,
            step: 1,
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "call".into(),
                name: "fixture".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![],
            usage: None,
            interrupted: false,
        },
        SessionEventPayload::ToolResult {
            turn: 1,
            step: 1,
            call_id: "call".into(),
            is_error: false,
            content: vec![ContentBlock::Text { text: text.into() }],
            error: None,
            meta: None,
        },
    ] {
        log.append(payload, 0, Some(SurfaceOp::Append), vec![], "gen", false)
            .unwrap();
    }
    log
}

#[tokio::test]
#[ignore = "requires disposable loopback PostgreSQL and MinIO services"]
async fn ambiguous_store_and_failed_append_recover_without_publishing_early() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture PG DSN");
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect(&dsn)
        .await
        .unwrap();
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(db, "agistack_external_spill_fixture");
    for schema in [
        include_str!("../../adapters-postgres/sql/session_surface_v1.sql"),
        include_str!("../../adapters-postgres/sql/spill_reservations_v1.sql"),
    ] {
        sqlx::raw_sql(schema).execute(&pool).await.unwrap();
    }
    let endpoint = std::env::var("AGISTACK_MINIO_FIXTURE_ENDPOINT").expect("fixture MinIO URL");
    assert!(endpoint
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0));
    let key = std::env::var("AGISTACK_MINIO_FIXTURE_ACCESS").expect("fixture credential");
    let secret = std::env::var("AGISTACK_MINIO_FIXTURE_SECRET").expect("fixture credential");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let bucket = connect(
        Some(&endpoint),
        "us-east-1",
        &key,
        &secret,
        &format!("agistack-composed-{nonce}"),
    )
    .await
    .unwrap();

    let ledger = PgSpillReservations::bind_authorized_scope(
        pool.clone(),
        "t".into(),
        "p".into(),
        "a".into(),
        "fixture".into(),
        128,
    )
    .unwrap();
    let backend =
        PreparedSpillObjects::bind_authorized_scope(bucket.clone(), "t", "p", "a", "s").unwrap();
    let first = store(&pool, &bucket, "s");
    let body = "不可变🧪结果";
    let wrong = "不可变🦀结果";

    // Simulate the exact durable state left by a client losing the PUT reply.
    assert_eq!(
        ledger.reserve("s", "lost", body).await.unwrap(),
        ReservationState::Pending
    );
    backend.put_once("lost", body).await.unwrap();
    assert!(first.load("s", "lost").await.unwrap().is_none());
    assert!(first.save("s", "lost", wrong).await.is_err());
    assert!(first.load("other", "lost").await.is_err());

    let recovered = store(&pool, &bucket, "s");
    recovered.save("s", "lost", body).await.unwrap();
    assert_eq!(
        recovered.load("s", "lost").await.unwrap().as_deref(),
        Some(body)
    );
    assert!(store(&pool, &bucket, "other")
        .load("other", "lost")
        .await
        .unwrap()
        .is_none());

    // A failed DB confirmation after the object has been written must not
    // expose it. A matching retry repairs the exact pending row.
    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_fixture_confirm() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture confirmation failure'; END; $$;
         CREATE TRIGGER fail_fixture_confirm BEFORE UPDATE ON public.agistack_spill_reservations_v1
         FOR EACH ROW WHEN (NEW.spill_id = 'confirm-fails')
         EXECUTE FUNCTION public.reject_fixture_confirm();",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(recovered.save("s", "confirm-fails", body).await.is_err());
    assert_eq!(
        backend.load("confirm-fails").await.unwrap().as_deref(),
        Some(body)
    );
    assert!(recovered
        .load("s", "confirm-fails")
        .await
        .unwrap()
        .is_none());
    sqlx::raw_sql(
        "DROP TRIGGER fail_fixture_confirm ON public.agistack_spill_reservations_v1;
         DROP FUNCTION public.reject_fixture_confirm();",
    )
    .execute(&pool)
    .await
    .unwrap();
    recovered.save("s", "confirm-fails", body).await.unwrap();

    let journal = PgSessionSurfaceStore::for_authorized_scope(pool.clone(), "t", "p", "a").unwrap();
    let mut log = initial_log("s", body);
    let before = log.events().to_vec();
    journal.append_events("s", &before).await.unwrap();
    let request = ToolResultSpillRequest {
        target_seq: before[1].seq,
        text_block: 0,
        inline_bytes: 0,
        timestamp_ms: 1,
        generation_digest: "gen",
    };
    assert!(
        spill_tool_result(&mut log, &RejectedAppend, &recovered, request)
            .await
            .is_err()
    );
    assert_eq!(journal.load_events("s").await.unwrap(), before);
    assert_eq!(log.events(), before);
    let receipt = spill_tool_result(&mut log, &journal, &recovered, request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        journal.load_events("s").await.unwrap().len(),
        before.len() + 1
    );
    assert_eq!(
        recovered
            .load("s", &receipt.spill_id)
            .await
            .unwrap()
            .as_deref(),
        Some(body)
    );

    // Admin-side tampering in this disposable bucket is never accepted or
    // repaired by this adapter, even with equal length or after deletion.
    let object_key = "agistack-spills/v1/t/p/a/s/lost";
    bucket
        .put(object_key, wrong.as_bytes().to_vec(), None)
        .await
        .unwrap();
    assert!(recovered.load("s", "lost").await.is_err());
    assert!(recovered.save("s", "lost", body).await.is_err());
    bucket.delete(object_key).await.unwrap();
    assert!(recovered.save("s", "lost", body).await.is_err());
    assert!(backend.load("lost").await.unwrap().is_none());
}
