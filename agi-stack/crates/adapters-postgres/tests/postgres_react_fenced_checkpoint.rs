use std::{
    num::NonZeroU64,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use agistack_adapters_postgres::{
    ExecutionAllocation, ExecutionAllocationRequest, PgAgentInbox, PgFencedCheckpointStore, PgPool,
};
use agistack_core::{
    agent::inbox::InboxScope, AgentAction, CheckpointStore, Clock, CoreError, CoreResult, Episode,
    LlmPort, MemoryDraft, ReActControl, ReActEngine, RunDirective, SessionState, SessionStatus,
    ToolHost, TranscriptEntry,
};
use async_trait::async_trait;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Notify;

struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1
    }
}

struct DeniedTools;
#[async_trait]
impl ToolHost for DeniedTools {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        panic!("the fixture must not dispatch a tool")
    }
}

struct PauseAtBoundary;
#[async_trait]
impl ReActControl for PauseAtBoundary {
    async fn directive(&self, _: &str, _: u64) -> CoreResult<RunDirective> {
        Ok(RunDirective::Pause)
    }
}

struct FinishModel {
    answer: &'static str,
    calls: AtomicUsize,
    gate: Option<Arc<DecisionGate>>,
}

#[derive(Default)]
struct DecisionGate {
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl LlmPort for FinishModel {
    async fn extract_memory(&self, _: &Episode) -> CoreResult<MemoryDraft> {
        panic!("the fixture must not extract memory")
    }
    async fn decide(
        &self,
        _: &str,
        _: u64,
        _: &[TranscriptEntry],
        tools: &[String],
    ) -> CoreResult<AgentAction> {
        assert!(tools.is_empty());
        self.calls.fetch_add(1, Ordering::Relaxed);
        if let Some(gate) = &self.gate {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        Ok(AgentAction::Finish {
            answer: self.answer.into(),
        })
    }
}

fn model(answer: &'static str, gate: Option<Arc<DecisionGate>>) -> Arc<FinishModel> {
    Arc::new(FinishModel {
        answer,
        calls: AtomicUsize::new(0),
        gate,
    })
}

fn engine(model: Arc<FinishModel>, store: Arc<PgFencedCheckpointStore>) -> ReActEngine {
    ReActEngine::new(model, Arc::new(DeniedTools), store, Arc::new(FixedClock))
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
    match inbox
        .take_execution_with_receipt(ExecutionAllocationRequest {
            request_id: name,
            worker_id: name,
            expected_predecessor: previous,
        })
        .await
        .unwrap()
    {
        ExecutionAllocation::Current(token) => token,
        ExecutionAllocation::Superseded => panic!("test expects a current owner"),
    }
}

#[tokio::test]
#[ignore = "requires disposable loopback PostgreSQL; no external LLM or tool credentials"]
async fn react_resumes_a_persisted_pause_and_cannot_commit_a_superseded_model_result() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let p1 = pool(&dsn).await;
    let p2 = pool(&dsn).await;
    let (db, first_pid): (String, i32) =
        sqlx::query_as("SELECT current_database(), pg_backend_pid()")
            .fetch_one(&p1)
            .await
            .unwrap();
    assert_eq!(db, "agistack_react_fenced_fixture");
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&p2)
        .await
        .unwrap();
    assert_ne!(first_pid, second_pid);
    sqlx::raw_sql(include_str!("../sql/agent_inbox_v1.sql"))
        .execute(&p1)
        .await
        .unwrap();

    let paused_run = inbox(&p1, "paused");
    let resumed_run = inbox(&p2, "paused");
    let old_epoch = allocate(&paused_run, "first-owner", None).await;
    let store = Arc::new(paused_run.open_fenced_checkpoint(old_epoch).await.unwrap());
    let unused = model("must not run during pause", None);
    let first = engine(unused.clone(), store.clone());
    assert_eq!(
        first
            .run_controlled("s", "goal", Some("p"), Arc::new(PauseAtBoundary))
            .await
            .unwrap()
            .status,
        SessionStatus::Paused
    );
    assert_eq!(unused.calls.load(Ordering::Relaxed), 0);

    let next_epoch = allocate(&resumed_run, "second-owner", Some(old_epoch)).await;
    assert!(first.accept_controlled_resume("s").await.is_err());
    assert!(store.delete("s").await.is_err());
    let active_store = Arc::new(
        resumed_run
            .open_fenced_checkpoint(next_epoch)
            .await
            .unwrap(),
    );
    let duplicate_handle = resumed_run
        .open_fenced_checkpoint(next_epoch)
        .await
        .unwrap();
    let resumed_llm = model("resumed from PostgreSQL", None);
    let resumed = engine(resumed_llm.clone(), active_store.clone());
    assert_eq!(
        resumed.accept_controlled_resume("s").await.unwrap().status,
        SessionStatus::Running
    );
    assert!(duplicate_handle
        .save(&SessionState::new("s", "old image", Some("p")))
        .await
        .is_err());
    assert!(active_store
        .save(&SessionState::new("s", "wrong project", Some("other")))
        .await
        .is_err());
    let completed = resumed
        .run("s", "ignored on restore", Some("p"))
        .await
        .unwrap();
    assert_eq!(completed.status, SessionStatus::Finished);
    assert_eq!(completed.goal, "goal");
    assert_eq!(completed.answer.as_deref(), Some("resumed from PostgreSQL"));
    assert_eq!(resumed_llm.calls.load(Ordering::Relaxed), 1);
    assert_eq!(active_store.load("s").await.unwrap().unwrap(), completed);

    let initial = inbox(&p1, "in-flight");
    let successor = inbox(&p2, "in-flight");
    let first_epoch = allocate(&initial, "old", None).await;
    let first_store = Arc::new(initial.open_fenced_checkpoint(first_epoch).await.unwrap());
    let gate = Arc::new(DecisionGate::default());
    let blocked = engine(
        model("late reply must not commit", Some(gate.clone())),
        first_store,
    );
    let task = tokio::spawn(async move { blocked.run("s", "same goal", Some("p")).await });
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .expect("old model fixture entered");
    let new_epoch = allocate(&successor, "new", Some(first_epoch)).await;
    let next_store = Arc::new(successor.open_fenced_checkpoint(new_epoch).await.unwrap());
    let next_engine = engine(model("authoritative answer", None), next_store.clone());
    let winner = next_engine.run("s", "same goal", Some("p")).await.unwrap();
    gate.release.notify_one();
    let old_result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("late model returned")
        .unwrap();
    assert!(
        matches!(old_result, Err(CoreError::Checkpoint(message)) if message.contains("no longer current"))
    );
    assert_eq!(next_store.load("s").await.unwrap().unwrap(), winner);
    assert_eq!(winner.answer.as_deref(), Some("authoritative answer"));

    let separate = inbox(&p2, "steering-only");
    separate
        .initialize_steering_checkpoint(SessionState::new("s", "separate", Some("p")))
        .await
        .unwrap();
    let epoch = allocate(&separate, "steering-owner", None).await;
    assert!(separate.open_fenced_checkpoint(epoch).await.is_err());
}
