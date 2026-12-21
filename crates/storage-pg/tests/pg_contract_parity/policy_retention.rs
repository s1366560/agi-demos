use super::*;
use agistack_runtime::{
    journal::{JournalBatch, JournalEntry, JournalRetention, ScopedJournal},
    ScopedJournalPort,
};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn shared_policy_uses_only_latest_run_per_project_tenant_and_owner() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let writer = ScopedJournal::owned("example.plugin", Arc::new(db.journal()));
    let reader = db.journal();
    let spec = JournalRetention {
        category: "run.v1",
        project: Some("project".into()),
        active: &["running", "awaiting_approval", "resumable"],
        terminal: &["completed", "cancelled"],
    };
    let pinned = || reader.policy_in_use("example.plugin", &spec, "original");
    let write = |tenant, owner, revision, project: &str, status: &str| {
        writer.compare_and_append(
            tenant,
            owner,
            JournalBatch {
                expected_revision: revision,
                body: "{}".into(),
                append: vec![JournalEntry {
                    category: spec.category.into(),
                    channel: "same-run".into(),
                    item: "session".into(),
                    seq: revision + 1,
                    body: serde_json::json!({
                        "project":project, "run_id":"same-run","status":status,
                        "checkpoint":{"artifact":"original"}
                    })
                    .to_string(),
                }],
                ..Default::default()
            },
        )
    };
    let append = |owner, revision, project: &str, status: &str| {
        write("tenant", owner, revision, project, status)
    };
    assert!(append("a", 0, "other", "running").await.unwrap());
    assert!(!pinned().await.unwrap());
    for (i, status) in spec.active.iter().enumerate() {
        assert!(append("a", i as i64 + 1, "project", status).await.unwrap());
        assert!(pinned().await.unwrap());
        assert!(!reader
            .policy_in_use("example.plugin", &spec, "new")
            .await
            .unwrap());
    }
    assert!(append("b", 0, "project", "cancelled").await.unwrap());
    assert!(pinned().await.unwrap());
    assert!(append("a", 4, "project", "completed").await.unwrap());
    assert!(!pinned().await.unwrap());
    assert!(append("b", 1, "project", "unknown").await.unwrap());
    assert!(pinned().await.is_err());
    assert!(append("b", 2, "project", "completed").await.unwrap());
    assert!(!pinned().await.unwrap());
    // Lower sequence in a different tenant cannot be hidden by tenant A.
    assert!(write("another", "a", 0, "project", "running")
        .await
        .unwrap());
    assert!(pinned().await.unwrap());
    assert!(write("another", "a", 1, "project", "completed")
        .await
        .unwrap());
    assert!(!pinned().await.unwrap());
    teardown_schema(&db, &schema).await;
    assert!(pinned().await.is_err());
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn first_policy_claim_and_retirement_cannot_both_win() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let lifecycle = db.journal();
    let writer = ScopedJournal::owned("example.plugin", Arc::new(db.journal()));
    let spec = JournalRetention {
        category: "run.v1",
        project: Some("p".into()),
        active: &["running"],
        terminal: &["completed"],
    };
    for i in 0..20 {
        let digest = format!("artifact-{i}");
        let retire = [digest.clone()];
        let user = format!("user-{i}");
        let claim = || {
            let body = serde_json::json!({
                "project": "p", "run_id": user, "status": "running",
                "checkpoint": {"artifact": digest}
            });
            writer.compare_and_append(
                "tenant",
                &user,
                JournalBatch {
                    policy_admission: Some((spec.project.clone(), digest.clone())),
                    body: "{}".into(),
                    append: vec![JournalEntry {
                        category: spec.category.into(),
                        channel: user.clone(),
                        item: "session".into(),
                        seq: 1,
                        body: body.to_string(),
                    }],
                    ..Default::default()
                },
            )
        };
        let close = || lifecycle.transition_policies("example.plugin", &spec, &retire, None);
        if i == 0 {
            assert!(claim().await.unwrap());
            assert!(!close().await.unwrap());
        } else if i == 1 {
            assert!(close().await.unwrap());
            assert!(claim().await.is_err());
            assert!(lifecycle
                .transition_policies("example.plugin", &spec, &[], Some(&digest))
                .await
                .unwrap());
            assert!(claim().await.unwrap());
        } else if i == 2 {
            // Uninstall is all-or-nothing even if only one slot is pinned.
            assert!(!lifecycle
                .transition_policies(
                    "example.plugin",
                    &spec,
                    &[digest.clone(), "artifact-0".into()],
                    None,
                )
                .await
                .unwrap());
            assert!(claim().await.unwrap());
        } else {
            let (accepted, retired) = tokio::join!(claim(), close());
            if retired.unwrap() {
                assert!(accepted
                    .unwrap_err()
                    .to_string()
                    .contains("policy admission closed"));
            } else {
                assert!(accepted.unwrap());
            }
        }
    }
    teardown_schema(&db, &schema).await;
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn policy_publication_is_recoverable_without_overwriting_newer_decisions() {
    let (db, schema) = setup_isolated_pg_store().await.unwrap();
    let adapter = db.journal();
    let spec = JournalRetention {
        category: "run.v1",
        project: Some("p".into()),
        active: &["running"],
        terminal: &["completed"],
    };
    let plugin = "example.plugin";
    let retire = ["previous".to_string()];
    let new = ["new".to_string()];
    let first = "a".repeat(64);
    let second = "b".repeat(64);
    let abandoned = "c".repeat(64);
    assert!(adapter
        .transition_policies(plugin, &spec, &new, None)
        .await
        .unwrap());
    let prepare = |token| adapter.prepare_policies(plugin, &spec, &retire, Some("new"), token);
    let finish = |token, commit| adapter.settle_policies(plugin, &spec, token, commit);
    // Recovery before the original transaction finishes must exclude late arrival.
    finish(&abandoned, false).await.unwrap();
    assert!(prepare(&abandoned).await.is_err());
    assert!(prepare(&first).await.unwrap());
    assert!(adapter
        .transition_policies(plugin, &spec, &[], Some("previous"))
        .await
        .is_err());
    assert!(prepare(&second).await.is_err());
    finish(&first, false).await.unwrap();
    finish(&first, false).await.unwrap();
    assert!(finish(&first, true).await.is_err());
    let read =
        |artifact: &str| {
            sqlx::query_scalar::<_,String>(
        "SELECT body FROM plugin_journal_state WHERE plugin_id=$1 AND tenant='' AND owner=''")
        .bind(format!(":policy:{}",serde_json::json!([plugin,"p",artifact]))).fetch_one(db.pool())
        };
    assert_eq!(read("previous").await.unwrap(), "open");
    assert_eq!(read("new").await.unwrap(), "retired");
    assert!(prepare(&second).await.unwrap());
    finish(&second, true).await.unwrap();
    finish(&first, false).await.unwrap();
    assert_eq!(read("previous").await.unwrap(), "retired");
    assert_eq!(read("new").await.unwrap(), "open");
    teardown_schema(&db, &schema).await;
}
