use agistack_adapters_postgres::{PgPool, PgSessionSurfaceStore};
use agistack_core::{
    agent::{
        session::{
            SessionEventEnvelope, SessionLog, SessionPersistencePort, TeamTaskSnapshot,
            TeamTaskStatus,
        },
        team_task_board::TeamTaskBoard,
        team_task_commit::{commit_team_task, TeamTaskCommit, TeamTaskCommitRequest},
    },
    CoreError, CoreResult,
};
use async_trait::async_trait;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Barrier;

struct FixtureJournal<'a> {
    pg: &'a PgSessionSurfaceStore,
    simultaneous_append: Option<&'a Barrier>,
    lose_success_response: bool,
}

#[async_trait]
impl SessionPersistencePort for FixtureJournal<'_> {
    async fn append_events(
        &self,
        session: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if let Some(gate) = self.simultaneous_append {
            tokio::time::timeout(std::time::Duration::from_secs(10), gate.wait())
                .await
                .expect("both fixture writers reached append");
        }
        self.pg.append_events(session, events).await?;
        if self.lose_success_response {
            return Err(CoreError::Storage(
                "fixture lost the committed response".into(),
            ));
        }
        Ok(())
    }

    async fn load_events(&self, session: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        self.pg.load_events(session).await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        self.pg.list_session_ids().await
    }
}

fn task(id: &str, subject: &str) -> TeamTaskSnapshot {
    TeamTaskSnapshot {
        id: id.into(),
        revision: 1,
        subject: subject.into(),
        description: String::new(),
        status: TeamTaskStatus::Pending,
        owner_id: None,
        owner_name: None,
        blocked_by: vec![],
        write_scopes: vec![],
    }
}

fn request<'a>(
    session: &'a str,
    snapshot: &'a TeamTaskSnapshot,
    expected: Option<u64>,
) -> TeamTaskCommitRequest<'a> {
    TeamTaskCommitRequest {
        session_id: session,
        inherited_event_count: 0,
        expected_revision: expected,
        snapshot,
        generation_digest: "fixture-gen",
        timestamp_ms: 1,
    }
}

async fn pool(dsn: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(dsn)
        .await
        .unwrap()
}

fn scoped(pool: &PgPool, tenant: &str, project: &str, account: &str) -> PgSessionSurfaceStore {
    PgSessionSurfaceStore::for_authorized_scope(pool.clone(), tenant, project, account).unwrap()
}

#[tokio::test]
#[ignore = "requires disposable loopback PostgreSQL for real journal compare-and-append"]
async fn concurrent_snapshots_and_lost_responses_preserve_one_authoritative_history() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let a = pool(&dsn).await;
    let b = pool(&dsn).await;
    let (database, first_pid): (String, i32) =
        sqlx::query_as("SELECT current_database(), pg_backend_pid()")
            .fetch_one(&a)
            .await
            .unwrap();
    assert_eq!(database, "agistack_team_task_commit_fixture");
    let second_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&b)
        .await
        .unwrap();
    assert_ne!(first_pid, second_pid);
    sqlx::raw_sql(include_str!("../sql/session_surface_v1.sql"))
        .execute(&a)
        .await
        .unwrap();
    let left = scoped(&a, "t", "p", "a");
    let right = scoped(&b, "t", "p", "a");

    let snapshot = task("shared", "initial");
    assert_eq!(
        commit_team_task(&left, request("s", &snapshot, None))
            .await
            .unwrap(),
        TeamTaskCommit::Appended { seq: 0 }
    );
    let mut edit_left = snapshot.clone();
    edit_left.revision = 2;
    edit_left.subject = "left edit".into();
    let mut edit_right = edit_left.clone();
    edit_right.subject = "right edit".into();

    // Both writers have actually finished reading/validating revision 1
    // before either enters PostgreSQL's journal CAS.
    let gate = Barrier::new(2);
    let l = FixtureJournal {
        pg: &left,
        simultaneous_append: Some(&gate),
        lose_success_response: false,
    };
    let r = FixtureJournal {
        pg: &right,
        simultaneous_append: Some(&gate),
        lose_success_response: false,
    };
    let (first, second) = tokio::join!(
        commit_team_task(&l, request("s", &edit_left, Some(1))),
        commit_team_task(&r, request("s", &edit_right, Some(1))),
    );
    let winning = match (first, second) {
        (Ok(TeamTaskCommit::Appended { seq: 1 }), Err(_)) => &edit_left,
        (Err(_), Ok(TeamTaskCommit::Appended { seq: 1 })) => &edit_right,
        other => panic!("both callers must not write the same task revision: {other:?}"),
    };
    assert_eq!(left.load_events("s").await.unwrap().len(), 2);
    assert_eq!(
        commit_team_task(&right, request("s", winning, Some(1)))
            .await
            .unwrap(),
        TeamTaskCommit::AlreadyCommitted { seq: 1 }
    );
    let mut wrong_generation = request("s", winning, Some(1));
    wrong_generation.generation_digest = "another-generation";
    assert!(commit_team_task(&right, wrong_generation).await.is_err());
    let mut invalid_revision = winning.clone();
    invalid_revision.revision = 4;
    assert!(
        commit_team_task(&right, request("s", &invalid_revision, Some(3)))
            .await
            .is_err()
    );

    let gate = Barrier::new(2);
    let l = FixtureJournal {
        pg: &left,
        simultaneous_append: Some(&gate),
        lose_success_response: false,
    };
    let r = FixtureJournal {
        pg: &right,
        simultaneous_append: Some(&gate),
        lose_success_response: false,
    };
    let same = task("same", "both proposed identical content");
    let (first, second) = tokio::join!(
        commit_team_task(&l, request("same", &same, None)),
        commit_team_task(&r, request("same", &same, None)),
    );
    assert!(matches!(
        (first, second),
        (
            Ok(TeamTaskCommit::Appended { seq: 0 }),
            Ok(TeamTaskCommit::AlreadyCommitted { seq: 0 })
        ) | (
            Ok(TeamTaskCommit::AlreadyCommitted { seq: 0 }),
            Ok(TeamTaskCommit::Appended { seq: 0 })
        )
    ));
    assert_eq!(left.load_events("same").await.unwrap().len(), 1);

    let disconnected = FixtureJournal {
        pg: &right,
        simultaneous_append: None,
        lose_success_response: true,
    };
    let mut later = winning.clone();
    later.revision = 3;
    later.status = TeamTaskStatus::InProgress;
    assert_eq!(
        commit_team_task(&disconnected, request("s", &later, Some(2)))
            .await
            .unwrap(),
        TeamTaskCommit::AlreadyCommitted { seq: 2 }
    );
    let events = left.load_events("s").await.unwrap();
    let mut parent = SessionLog::from_events("s", events, 0).unwrap();
    let board = TeamTaskBoard::from_authorized_session(&parent).unwrap();
    assert_eq!(board.task("shared"), Some(&later));
    assert_eq!(
        commit_team_task(&left, request("s", winning, Some(1)))
            .await
            .unwrap(),
        TeamTaskCommit::AlreadyCommitted { seq: 1 }
    );

    for (t, p, a) in [
        ("outside", "p", "a"),
        ("t", "outside", "a"),
        ("t", "p", "outside"),
    ] {
        let independent = scoped(&b, t, p, a);
        assert!(independent.load_events("s").await.unwrap().is_empty());
        assert!(
            commit_team_task(&independent, request("s", winning, Some(1)))
                .await
                .is_err()
        );
    }
    let child = parent.fork("child", None, 7).unwrap();
    left.append_events("child", child.events()).await.unwrap();
    let unrelated = task("child-own", "child only");
    assert!(commit_team_task(&right, request("child", &unrelated, None))
        .await
        .is_err());
    let mut verified = request("child", &unrelated, None);
    verified.inherited_event_count = child.inherited_event_count();
    assert_eq!(
        commit_team_task(&right, verified).await.unwrap(),
        TeamTaskCommit::Appended {
            seq: child.events().len() as u64
        }
    );

    sqlx::raw_sql(
        "CREATE FUNCTION public.reject_team_task_append() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture rejected event insert'; END; $$;
         CREATE TRIGGER reject_team_task_fixture BEFORE INSERT ON public.agistack_session_surface_events_v1
         FOR EACH ROW WHEN (NEW.session_id = 'failure') EXECUTE FUNCTION public.reject_team_task_append();"
    ).execute(&a).await.unwrap();
    let pending = task("pending", "retry safely");
    assert!(commit_team_task(&left, request("failure", &pending, None))
        .await
        .is_err());
    assert!(right.load_events("failure").await.unwrap().is_empty());
    sqlx::raw_sql(
        "DROP TRIGGER reject_team_task_fixture ON public.agistack_session_surface_events_v1;
         DROP FUNCTION public.reject_team_task_append();",
    )
    .execute(&a)
    .await
    .unwrap();
    assert_eq!(
        commit_team_task(&right, request("failure", &pending, None))
            .await
            .unwrap(),
        TeamTaskCommit::Appended { seq: 0 }
    );
}
