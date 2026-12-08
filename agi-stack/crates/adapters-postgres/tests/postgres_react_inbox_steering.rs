use std::{num::NonZeroU64, sync::Arc};

use agistack_adapters_postgres::{
    ExecutionAllocation, ExecutionAllocationRequest, PgAgentInbox, PgFencedCheckpointStore, PgPool,
};
use agistack_core::{
    agent::inbox::{InboxDisposition, InboxLane, InboxScope},
    AgentAction, CheckpointStore, Clock, CoreResult, Episode, LlmPort, MemoryDraft, ReActControl,
    ReActEngine, Role, RunDirective, SessionState, SessionStatus, ToolHost, TranscriptEntry,
};
use async_trait::async_trait;
use sqlx::postgres::PgPoolOptions;

struct ClockStub;
impl Clock for ClockStub {
    fn now_ms(&self) -> i64 {
        1
    }
}

struct NoTools;
#[async_trait]
impl ToolHost for NoTools {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }

    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        panic!("fixture must never call tools")
    }
}

struct InspectHuman(&'static [&'static str]);
#[async_trait]
impl LlmPort for InspectHuman {
    async fn extract_memory(&self, _: &Episode) -> CoreResult<MemoryDraft> {
        panic!("fixture must never extract memories")
    }

    async fn decide(
        &self,
        _: &str,
        _: u64,
        transcript: &[TranscriptEntry],
        tools: &[String],
    ) -> CoreResult<AgentAction> {
        assert!(tools.is_empty());
        let human: Vec<&str> = transcript
            .iter()
            .filter(|entry| entry.role == Role::Human)
            .map(|entry| entry.content.as_str())
            .collect();
        assert_eq!(human, self.0);
        Ok(AgentAction::Finish {
            answer: "fixture complete".into(),
        })
    }
}

fn engine(checkpoint: Arc<PgFencedCheckpointStore>, human: &'static [&'static str]) -> ReActEngine {
    ReActEngine::new(
        Arc::new(InspectHuman(human)),
        Arc::new(NoTools),
        checkpoint,
        Arc::new(ClockStub),
    )
}

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

fn inbox(pool: &PgPool, run: &str) -> PgAgentInbox {
    PgAgentInbox::for_authorized_run(
        pool.clone(),
        InboxScope::from_authorized_run("t", "p", "a", "s", run).unwrap(),
    )
}

async fn allocate(inbox: &PgAgentInbox, name: &str, previous: Option<NonZeroU64>) -> NonZeroU64 {
    let result = inbox
        .take_execution_with_receipt(ExecutionAllocationRequest {
            request_id: name,
            worker_id: name,
            expected_predecessor: previous,
        })
        .await
        .unwrap();
    let ExecutionAllocation::Current(epoch) = result else {
        panic!("expected a current execution")
    };
    epoch
}

fn candidate(id: &str, content: &str) -> SessionState {
    let mut state = SessionState::new("s", "goal", Some("p"));
    state.push_unique(TranscriptEntry::new(0, Role::Human, content));
    state.applied_steering_ids.push(id.to_owned());
    state
}

#[tokio::test]
#[ignore = "requires isolated loopback PostgreSQL; no external tools or model"]
async fn react_applies_only_claimed_human_steering_and_rolls_back_on_receipt_failure() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let p1 = pool(&dsn).await;
    let p2 = pool(&dsn).await;
    let (db, a): (String, i32) = sqlx::query_as("SELECT current_database(), pg_backend_pid()")
        .fetch_one(&p1)
        .await
        .unwrap();
    assert_eq!(db, "agistack_react_steering_fixture");
    let b: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&p2)
        .await
        .unwrap();
    assert_ne!(a, b);
    sqlx::raw_sql(include_str!("../sql/agent_inbox_v1.sql"))
        .execute(&p1)
        .await
        .unwrap();

    let first_inbox = inbox(&p1, "takeover");
    let second_inbox = inbox(&p2, "takeover");
    first_inbox
        .enqueue("first", InboxLane::Steer, "first human")
        .await
        .unwrap();
    first_inbox
        .enqueue("follow", InboxLane::FollowUp, "not steering")
        .await
        .unwrap();
    first_inbox
        .enqueue("inject", InboxLane::Inject, "also not steering")
        .await
        .unwrap();
    first_inbox
        .enqueue("second", InboxLane::Steer, "second human")
        .await
        .unwrap();
    let epoch = allocate(&first_inbox, "old", None).await;
    let previous = first_inbox.open_fenced_checkpoint(epoch).await.unwrap();
    assert!(previous
        .save(&candidate("first", "first human"))
        .await
        .is_err());
    assert!(previous.directive("another-session", 0).await.is_err());
    let RunDirective::Steer(first) = previous.directive("s", 0).await.unwrap() else {
        panic!("steering should be pending")
    };
    assert_eq!(first.id, "first");
    let claimed = first_inbox
        .claim_next(InboxLane::Steer, epoch)
        .await
        .unwrap()
        .unwrap();
    assert!(first_inbox
        .settle(&claimed, InboxDisposition::Applied)
        .await
        .is_err());
    assert!(previous
        .acknowledge_steering("s", "first", 0)
        .await
        .is_err());
    assert!(previous
        .save(&candidate("first", "not the claimed text"))
        .await
        .is_err());

    let new_epoch = allocate(&second_inbox, "new", Some(epoch)).await;
    assert!(previous
        .save(&candidate("first", "first human"))
        .await
        .is_err());
    let active = Arc::new(
        second_inbox
            .open_fenced_checkpoint(new_epoch)
            .await
            .unwrap(),
    );
    let control: Arc<dyn ReActControl> = active.clone();
    let completed = engine(active.clone(), &["first human", "second human"])
        .run_controlled("s", "goal", Some("p"), control)
        .await
        .unwrap();
    assert_eq!(completed.status, SessionStatus::Finished);
    assert_eq!(completed.applied_steering_ids, ["first", "second"]);
    assert_eq!(active.load("s").await.unwrap().unwrap(), completed);
    assert_eq!(
        second_inbox.disposition("first").await.unwrap(),
        Some(InboxDisposition::Applied)
    );
    assert_eq!(
        second_inbox.disposition("second").await.unwrap(),
        Some(InboxDisposition::Applied)
    );
    assert_eq!(second_inbox.disposition("follow").await.unwrap(), None);
    assert_eq!(second_inbox.disposition("inject").await.unwrap(), None);
    assert!(matches!(
        active.directive("s", completed.round).await.unwrap(),
        RunDirective::Continue
    ));

    let failing = inbox(&p1, "failure");
    failing
        .enqueue("original", InboxLane::Steer, "retry human")
        .await
        .unwrap();
    let token = allocate(&failing, "owner", None).await;
    let old = Arc::new(failing.open_fenced_checkpoint(token).await.unwrap());
    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_engine_inbox_projection() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture rejected the inbox receipt'; END; $$;
         CREATE TRIGGER fail_engine_inbox_fixture BEFORE UPDATE ON public.agistack_agent_inboxes_v1
         FOR EACH ROW WHEN (NEW.run_id = 'failure' AND NEW.engine_checkpoint IS NOT NULL
             AND OLD.snapshot IS DISTINCT FROM NEW.snapshot)
         EXECUTE FUNCTION public.reject_engine_inbox_projection();"
    ).execute(&p2).await.unwrap();
    assert!(engine(old.clone(), &["retry human"])
        .run_controlled("s", "goal", Some("p"), old.clone())
        .await
        .is_err());
    assert!(old.load("s").await.unwrap().is_none());
    assert_eq!(failing.disposition("original").await.unwrap(), None);
    sqlx::raw_sql(
        "DROP TRIGGER fail_engine_inbox_fixture ON public.agistack_agent_inboxes_v1;
         DROP FUNCTION public.reject_engine_inbox_projection();",
    )
    .execute(&p2)
    .await
    .unwrap();
    let takeover = inbox(&p2, "failure");
    let new_token = allocate(&takeover, "replacement", Some(token)).await;
    let retried = Arc::new(takeover.open_fenced_checkpoint(new_token).await.unwrap());
    let state = engine(retried.clone(), &["retry human"])
        .run_controlled("s", "goal", Some("p"), retried)
        .await
        .unwrap();
    assert_eq!(state.applied_steering_ids, ["original"]);
    assert_eq!(
        takeover.disposition("original").await.unwrap(),
        Some(InboxDisposition::Applied)
    );
}
