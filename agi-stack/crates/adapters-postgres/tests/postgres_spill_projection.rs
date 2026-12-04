use agistack_adapters_postgres::{PgPool, PgSessionSurfaceStore, PgSpillStore};
use agistack_core::agent::{
    session::{
        ContentBlock, SessionEventEnvelope, SessionEventPayload, SessionLog,
        SessionPersistencePort, SurfaceOp, ToolCallSpec,
    },
    spill::{spill_read, SpillStorePort},
    spill_projection::{spill_tool_result, ToolResultSpillRequest},
};
use agistack_core::{CoreError, CoreResult};
use async_trait::async_trait;
use sqlx::postgres::PgPoolOptions;

struct RejectedJournal;

#[async_trait]
impl SessionPersistencePort for RejectedJournal {
    async fn append_events(&self, _: &str, _: &[SessionEventEnvelope]) -> CoreResult<()> {
        Err(CoreError::Storage("fixture declined journal append".into()))
    }
    async fn load_events(&self, _: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        unreachable!()
    }
    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        unreachable!()
    }
}

fn initial_session(text: &str) -> SessionLog {
    let mut log = SessionLog::new("s");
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
        log.append(
            payload,
            0,
            Some(SurfaceOp::Append),
            vec![],
            "generation",
            false,
        )
        .unwrap();
    }
    log
}

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "explicit disposable postgres required"]
async fn spill_quota_race_and_full_quota_reconnect_retry() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("disposable test DSN");
    let first = pool(&dsn).await;
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&first)
        .await
        .unwrap();
    assert_eq!(db, "agistack_spill_surface_fixture");
    for schema in [
        include_str!("../sql/session_surface_v1.sql"),
        include_str!("../sql/spill_v1.sql"),
    ] {
        sqlx::raw_sql(schema).execute(&first).await.unwrap();
    }
    let second = pool(&dsn).await;
    let first_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&first)
        .await
        .unwrap();
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&second)
        .await
        .unwrap();
    assert_ne!(first_pid, second_pid);
    {
        let a = PgSpillStore::for_authorized_scope(first.clone(), "t", "p", "race", 4).unwrap();
        let b = PgSpillStore::for_authorized_scope(second.clone(), "t", "p", "race", 4).unwrap();
        let (ra, rb) = tokio::join!(a.save("s", "one", "abcd"), b.save("s", "two", "efgh"));
        let (winner, loser) = match (ra, rb) {
            (Ok(()), Err(loser)) => ("one", loser),
            (Err(loser), Ok(())) => ("two", loser),
            other => panic!("expected one capacity winner: {other:?}"),
        };
        assert!(loser.to_string().contains("scope quota exhausted"));
        assert!(a.load("s", winner).await.unwrap().is_some());
        for (t, p, a) in [
            ("foreign", "p", "race"),
            ("t", "foreign", "race"),
            ("t", "p", "foreign"),
        ] {
            let other = PgSpillStore::for_authorized_scope(first.clone(), t, p, a, 4).unwrap();
            assert!(other.load("s", winner).await.unwrap().is_none());
            other.save("s", winner, "zzzz").await.unwrap();
        }
        assert!(a.load("other-session", winner).await.unwrap().is_none());
    }

    let text = "原始🙂\n".repeat(490);
    let original = initial_session(&text);
    let request = ToolResultSpillRequest {
        target_seq: 1,
        text_block: 0,
        inline_bytes: 20,
        timestamp_ms: 1,
        generation_digest: "generation",
    };
    {
        let journal =
            PgSessionSurfaceStore::for_authorized_scope(first.clone(), "t", "p", "a").unwrap();
        let spills =
            PgSpillStore::for_authorized_scope(second.clone(), "t", "p", "a", text.len()).unwrap();
        journal.append_events("s", original.events()).await.unwrap();
        let mut copy = original.clone();
        let error = spill_tool_result(&mut copy, &RejectedJournal, &spills, request)
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("fixture declined journal append"));
        assert_eq!(copy.events(), original.events());
    }
    first.close().await;
    second.close().await;

    let next_journal = pool(&dsn).await;
    let next_spills = pool(&dsn).await;
    let journal =
        PgSessionSurfaceStore::for_authorized_scope(next_journal.clone(), "t", "p", "a").unwrap();
    let spills =
        PgSpillStore::for_authorized_scope(next_spills.clone(), "t", "p", "a", text.len()).unwrap();
    let mut restored =
        SessionLog::from_events("s", journal.load_events("s").await.unwrap(), 0).unwrap();
    assert_eq!(restored.events(), original.events());
    assert!(spills
        .save("s", "new", "x")
        .await
        .unwrap_err()
        .to_string()
        .contains("scope quota exhausted"));
    let receipt = spill_tool_result(&mut restored, &journal, &spills, request)
        .await
        .unwrap()
        .unwrap();
    let events = journal.load_events("s").await.unwrap();
    assert_eq!(events.len(), original.events().len() + 1);
    let mut replayed = SessionLog::from_events("s", events, 0).unwrap();
    assert_eq!(replayed.transcript_events(), original.transcript_events());
    let model = replayed.derive_messages();
    assert_eq!(model[1].call_id.as_deref(), Some("call"));
    assert!(
        matches!(&model[1].content[0],ContentBlock::SpillPreview{spill_id,..} if spill_id==&receipt.spill_id)
    );
    let mut actual = String::new();
    let mut cursor = 0;
    loop {
        let page = spill_read(&spills, "s", &receipt.spill_id, cursor, 255, 20)
            .await
            .unwrap();
        actual.push_str(&page.text);
        let Some(next) = page.next_byte else { break };
        cursor = next;
    }
    assert_eq!(actual, text);
    let usage: (i64, i64) = sqlx::query_as(
        "SELECT count(*),sum(octet_length(content)) FROM public.agistack_spill_blobs_v1
         WHERE tenant_id='t' AND project_id='p' AND account_id='a'",
    )
    .fetch_one(&next_spills)
    .await
    .unwrap();
    assert_eq!(usage, (1, text.len() as i64));
}
