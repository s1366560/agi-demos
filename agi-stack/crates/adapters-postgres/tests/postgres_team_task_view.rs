use std::num::NonZeroU64;

use agistack_adapters_postgres::{
    PgSessionSurfaceStore, TeamTaskForkProof, TeamTaskRead, TeamTaskReadView,
};
use agistack_core::agent::{
    session::{
        SessionEventPayload, SessionLog, SessionPersistencePort, TeamTaskSnapshot, TeamTaskStatus,
    },
    team_task_commit::{commit_team_task, TeamTaskCommitRequest},
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;

fn task(id: &str) -> TeamTaskSnapshot {
    TeamTaskSnapshot {
        id: id.into(),
        revision: 1,
        subject: id.into(),
        description: "not part of the view".into(),
        status: TeamTaskStatus::Pending,
        owner_id: Some("internal-worker".into()),
        owner_name: Some("internal label".into()),
        blocked_by: vec![],
        write_scopes: vec!["sensitive-collaboration-path".into()],
    }
}

async fn write(store: &PgSessionSurfaceStore, session: &str, inherited: u64, id: &str) {
    commit_team_task(
        store,
        TeamTaskCommitRequest {
            session_id: session,
            inherited_event_count: inherited,
            expected_revision: None,
            snapshot: &task(id),
            generation_digest: "fixture-gen",
            timestamp_ms: 1,
        },
    )
    .await
    .unwrap();
}

fn view(result: TeamTaskRead) -> TeamTaskReadView {
    let TeamTaskRead::Available { view } = result else {
        panic!("expected scoped view: {result:?}")
    };
    view
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL with private synthetic session data"]
async fn reads_only_complete_owned_journal_and_excludes_parent_and_legacy_data() {
    let dsn = std::env::var("AGISTACK_SESSION_SURFACE_TEST_DSN").expect("fixture DSN");
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&dsn)
        .await
        .unwrap();
    let db: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(db, "agistack_team_task_view_fixture");
    sqlx::raw_sql(include_str!("../sql/session_surface_v1.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let store = PgSessionSurfaceStore::for_authorized_scope(pool.clone(), "t", "p", "a").unwrap();
    assert!(matches!(
        store.read_team_task_view("parent", None).await.unwrap(),
        TeamTaskRead::JournalMissing
    ));

    // A legacy plan can coexist. This fixture does not mount its signed
    // route; it proves that the native reader does not use legacy storage.
    sqlx::raw_sql(
        "CREATE TEMP TABLE fixture_legacy_plan (session_id text, title text);
         INSERT INTO fixture_legacy_plan VALUES ('parent', 'legacy title');",
    )
    .execute(&pool)
    .await
    .unwrap();

    write(&store, "parent", 0, "parent-only").await;
    let parent_rows = store.load_events("parent").await.unwrap();
    let mut parent = SessionLog::from_events("parent", parent_rows, 0).unwrap();
    let child = parent.fork("child", None, 2).unwrap();
    store.append_events("child", child.events()).await.unwrap();
    write(&store, "child", child.inherited_event_count(), "child-only").await;
    write(&store, "parent", 0, "parent-later").await;

    let parent_view = view(store.read_team_task_view("parent", None).await.unwrap());
    assert_eq!(parent_view.source, "session-journal-v1");
    assert_eq!(parent_view.next_seq, 2);
    assert_eq!(
        parent_view
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        ["parent-later", "parent-only"]
    );
    assert!(parent_view.tasks.iter().all(|task| task.ready));
    let serialized = serde_json::to_string(&parent_view).unwrap();
    for absent in [
        "legacy title",
        "sensitive-collaboration-path",
        "internal-worker",
        "not part of the view",
    ] {
        assert!(!serialized.contains(absent));
    }

    assert!(matches!(
        store.read_team_task_view("child", None).await.unwrap(),
        TeamTaskRead::ForkProofRequired
    ));
    let exact = TeamTaskForkProof {
        parent_session_id: "parent",
        inherited_event_count: NonZeroU64::new(child.inherited_event_count()).unwrap(),
    };
    let child_view = view(
        store
            .read_team_task_view("child", Some(exact))
            .await
            .unwrap(),
    );
    assert_eq!(child_view.tasks.len(), 1);
    assert_eq!(child_view.tasks[0].id, "child-only");

    let wrong_count = TeamTaskForkProof {
        inherited_event_count: NonZeroU64::new(2).unwrap(),
        ..exact
    };
    assert!(store
        .read_team_task_view("child", Some(wrong_count))
        .await
        .is_err());
    write(&store, "unrelated", 0, "different-prefix").await;
    let wrong_source = TeamTaskForkProof {
        parent_session_id: "unrelated",
        ..exact
    };
    assert!(store
        .read_team_task_view("child", Some(wrong_source))
        .await
        .is_err());
    for (t, p, a) in [
        ("other", "p", "a"),
        ("t", "other", "a"),
        ("t", "p", "other"),
    ] {
        let outside = PgSessionSurfaceStore::for_authorized_scope(pool.clone(), t, p, a).unwrap();
        assert!(matches!(
            outside.read_team_task_view("parent", None).await.unwrap(),
            TeamTaskRead::JournalMissing
        ));
    }

    let mut oversized = SessionLog::new("oversized");
    oversized
        .append(
            SessionEventPayload::Unknown {
                event_type: "fixture".into(),
                raw: json!({"text":"a".repeat(4 * 1024 * 1024)}),
            },
            1,
            None,
            vec![],
            "fixture-gen",
            true,
        )
        .unwrap();
    store
        .append_events("oversized", oversized.events())
        .await
        .unwrap();
    assert!(matches!(
        store.read_team_task_view("oversized", None).await.unwrap(),
        TeamTaskRead::JournalTooLarge
    ));

    sqlx::query(
        "UPDATE public.agistack_session_surface_heads_v1 SET next_seq=3 WHERE
          tenant_id='t' AND project_id='p' AND account_id='a' AND session_id='parent'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(store.read_team_task_view("parent", None).await.is_err());
}
