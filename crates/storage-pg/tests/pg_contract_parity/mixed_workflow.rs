//! Legacy binaries append the checkpoint without JournalBatch::policy_admission.
//! Exercise that wire format with a separate writer pool and the real lifecycle.
use super::*;
use agistack_runtime::{
    journal::{JournalBatch, JournalEntry, JournalRetention, ScopedJournal},
    ScopedJournalPort,
};
use serde_json::json;
use std::sync::Arc;

const PLUGIN: &str = "agistack.workflows";
const CATEGORY: &str = "workflow.run.v1";

fn retention(project: Option<&str>) -> JournalRetention {
    JournalRetention {
        category: CATEGORY,
        project: project.map(str::to_owned),
        active: &["running", "awaiting_approval", "resumable"],
        terminal: &["completed", "failed", "cancelled"],
    }
}

async fn other_host(schema: &str) -> PgStore {
    let schema = schema.to_owned();
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            let sql = format!("SET search_path TO \"{schema}\"");
            Box::pin(async move {
                conn.execute(sql.as_str()).await?;
                Ok(())
            })
        })
        .connect(&std::env::var("TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    PgStore::from_pool(pool)
}

fn old_batch(rev: i64, project: Option<&str>, artifact: &str, status: &str) -> JournalBatch {
    let mut body = json!({
        "run_id": "run", "status": status, "checkpoint": {"artifact": artifact, "binding": "bound-session"}
    });
    if let Some(project) = project {
        body["project"] = project.into();
    }
    JournalBatch {
        expected_revision: rev,
        body: "{}".into(),
        append: vec![JournalEntry {
            category: CATEGORY.into(),
            seq: rev + 1,
            channel: "run".into(),
            item: "session".into(),
            body: body.to_string(),
        }],
        ..Default::default()
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn legacy_checkpoint_cannot_skip_a_retirement_or_poison_its_owner_clock() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let old = other_host(&schema).await;
    let writer = ScopedJournal::owned(PLUGIN, Arc::new(old.journal()));
    let lifecycle = db.journal();
    let project = Some("project \"alpha\"");
    let spec = retention(project);
    let close = |digest: &str| vec![digest.to_owned()];
    assert!(lifecycle
        .transition_policies(PLUGIN, &spec, &close("old"), None)
        .await
        .unwrap());

    // A late legacy installer must not reopen a completed retirement.
    assert!(old
        .journal()
        .transition_policies(PLUGIN, &spec, &[], Some("old"))
        .await
        .is_err());

    // The same owner and run ID in a different project are independent.
    let append = |rev, p: Option<&str>, digest: &str, status: &str| {
        writer.compare_and_append("tenant", "owner", old_batch(rev, p, digest, status))
    };
    assert!(append(0, Some("other"), "old", "running").await.unwrap());
    // A projectless legacy entry must not shadow this project, even with
    // an otherwise admissible digest or an unsigned terminal backfill.
    assert!(append(1, None, "available", "running").await.is_err());
    let mut unsigned = old_batch(1, None, "available", "completed");
    unsigned.append[0].body =
        json!({"run_id":"run", "status":"completed", "checkpoint":null}).to_string();
    assert!(writer
        .compare_and_append("tenant", "owner", unsigned)
        .await
        .is_err());
    for p in [project, None] {
        assert!(append(1, p, "old", "running").await.is_err());
        assert_eq!(writer.load("tenant", "owner").await.unwrap().unwrap().0, 1);
    }
    assert!(append(1, project, "new", "awaiting_approval")
        .await
        .unwrap());
    assert!(!lifecycle
        .transition_policies(PLUGIN, &spec, &close("new"), None)
        .await
        .unwrap());
    assert!(append(2, project, "new", "completed").await.unwrap());
    assert!(lifecycle
        .transition_policies(PLUGIN, &spec, &close("new"), None)
        .await
        .unwrap());
    assert!(append(3, project, "new", "running").await.is_err());

    let unscoped = ScopedJournal::owned(PLUGIN, Arc::new(old.journal()));
    assert!(unscoped
        .compare_and_append("t", "legacy", old_batch(0, None, "legacy", "running"))
        .await
        .unwrap());
    assert!(!lifecycle
        .transition_policies(PLUGIN, &spec, &close("legacy"), None)
        .await
        .unwrap());
    assert!(unscoped
        .compare_and_append("t", "legacy", old_batch(1, project, "legacy", "completed"))
        .await
        .unwrap());
    // The new host backfilled the project. Its final checkpoint supersedes
    // the unscoped one even when querying another project's retained runs.
    assert!(!lifecycle
        .policy_in_use(PLUGIN, &retention(Some("other")), "legacy")
        .await
        .unwrap());
    assert!(lifecycle
        .transition_policies(PLUGIN, &retention(None), &close("legacy"), None)
        .await
        .unwrap());
    // A second project cannot use the stale unscoped checkpoint to bypass retirement.
    assert!(unscoped
        .compare_and_append(
            "t",
            "legacy",
            old_batch(2, Some("other"), "legacy", "running")
        )
        .await
        .is_err());
    assert!(unscoped
        .compare_and_append(
            "t",
            "fresh",
            old_batch(0, Some("other"), "legacy", "running")
        )
        .await
        .is_err());

    // An unrelated plugin is free to use the same category for opaque data.
    let other = ScopedJournal::owned("other.plugin", Arc::new(old.journal()));
    let mut opaque = old_batch(0, None, "old", "running");
    opaque.append[0].body = "not JSON".into();
    assert!(other
        .compare_and_append("tenant", "owner", opaque)
        .await
        .unwrap());
    old.pool().close().await;
    teardown_schema(&db, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn legacy_insert_and_remote_retirement_have_one_winner() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let old = other_host(&schema).await;
    let writer = ScopedJournal::owned(PLUGIN, Arc::new(old.journal()));
    let lifecycle = db.journal();
    let spec = retention(Some("project"));
    for i in 0..24 {
        let digest = format!("artifact-{i}");
        let retire = [digest.clone()];
        let user = format!("writer-{i}");
        let project = (i % 2 == 0).then_some("project");
        let batch = old_batch(0, project, &digest, "running");
        let (admission, retirement) = tokio::join!(
            writer.compare_and_append("tenant", &user, batch),
            lifecycle.transition_policies(PLUGIN, &spec, &retire, None)
        );
        if retirement.unwrap() {
            assert!(admission.is_err());
            assert!(writer.load("tenant", &user).await.unwrap().is_none());
        } else {
            assert!(admission.unwrap());
            assert!(lifecycle
                .policy_in_use(PLUGIN, &spec, &digest)
                .await
                .unwrap());
        }
    }
    old.pool().close().await;
    teardown_schema(&db, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn disconnected_publisher_blocks_old_claims_until_independent_recovery() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let old = other_host(&schema).await;
    let writer = ScopedJournal::owned(PLUGIN, Arc::new(old.journal()));
    let spec = retention(Some("project"));
    let ticket = "a".repeat(64);
    let publisher = other_host(&schema).await;
    assert!(publisher
        .journal()
        .prepare_policies(
            PLUGIN,
            &spec,
            &["previous".to_owned()],
            Some("candidate"),
            &ticket,
        )
        .await
        .unwrap());
    publisher.pool().close().await;

    for digest in ["previous", "candidate"] {
        for project in [None, Some("project")] {
            assert!(writer
                .compare_and_append("tenant", "owner", old_batch(0, project, digest, "running"))
                .await
                .is_err());
        }
    }
    assert!(writer.load("tenant", "owner").await.unwrap().is_none());
    // Only the affected project is fenced; no pool connection is held by
    // the publisher during the outage.
    assert!(writer
        .compare_and_append(
            "tenant",
            "owner",
            old_batch(0, Some("other"), "previous", "running")
        )
        .await
        .unwrap());
    db.journal()
        .settle_policies(PLUGIN, &spec, &ticket, false)
        .await
        .unwrap();
    assert!(writer
        .compare_and_append(
            "tenant",
            "owner",
            old_batch(1, Some("project"), "previous", "running")
        )
        .await
        .unwrap());
    old.pool().close().await;
    teardown_schema(&db, &schema).await;
}
