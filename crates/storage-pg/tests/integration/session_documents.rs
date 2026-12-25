//! Cloud plan, todo and goal stores must use the same session authority as the host.
use agistack_core::ports::session_document::{SessionDocumentError as Error, SessionDocumentPort};
use agistack_storage_pg::PgStore;
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn scoped_documents_survive_reopen_and_fence_concurrent_approval() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let db = PgStore::connect(&url, 4).await.unwrap();
    db.migrate().await.unwrap();
    let sid = Uuid::new_v4().to_string();
    let plans = db.session_documents("a", "plans");
    let create = |tenant: &'static str, project: &'static str| {
        sqlx::query("INSERT INTO session_headers (tenant_id,project_id,session_id,created_at_ms,updated_at_ms) VALUES ($1,$2,$3,1,1)")
            .bind(tenant).bind(project).bind(&sid).execute(db.pool())
    };
    assert_eq!(plans.read("org", &sid).await, Err(Error::NotFound));
    assert_eq!(
        plans
            .compare_exchange("org", &sid, Default::default(), json!({}))
            .await,
        Err(Error::NotFound)
    );
    create("org", "a").await.unwrap();
    create("org", "b").await.unwrap();
    assert_eq!(plans.read("other", &sid).await, Err(Error::Forbidden));
    assert_eq!(
        plans
            .compare_exchange("other", &sid, Default::default(), json!({}))
            .await,
        Err(Error::Forbidden)
    );
    let initial = plans.read("org", &sid).await.unwrap().revision;
    assert_eq!(initial.number, 0);
    let pending = json!({"status":"pending_approval"});
    plans
        .compare_exchange("org", &sid, initial, pending.clone())
        .await
        .unwrap();
    assert_eq!(
        plans
            .compare_exchange("org", &sid, initial, json!({}))
            .await,
        Err(Error::Conflict)
    );
    let other = db.session_documents("b", "plans");
    let other_empty = other.read("org", &sid).await.unwrap();
    assert!(other_empty.value.is_none());
    other
        .compare_exchange("org", &sid, other_empty.revision, json!({"mode":"execute"}))
        .await
        .unwrap();
    let reopened = PgStore::connect(&url, 2).await.unwrap();
    let peer = reopened.session_documents("a", "plans");
    let snapshot = peer.read("org", &sid).await.unwrap();
    assert_eq!(snapshot.value, Some(pending));
    let (approve, reject) = tokio::join!(
        plans.compare_exchange("org", &sid, snapshot.revision, json!("approved")),
        peer.compare_exchange("org", &sid, snapshot.revision, json!("rejected"))
    );
    assert!(matches!(
        (approve, reject),
        (Ok(()), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(()))
    ));
    let committed = plans.read("org", &sid).await.unwrap().revision;
    assert_eq!(committed.number, 2);
    for purpose in ["todos", "goals"] {
        let docs = db.session_documents("a", purpose);
        let before = docs.read("org", &sid).await.unwrap().revision;
        docs.compare_exchange("org", &sid, before, json!(purpose))
            .await
            .unwrap();
        assert_eq!(
            reopened
                .session_documents("a", purpose)
                .read("org", &sid)
                .await
                .unwrap()
                .value,
            Some(json!(purpose))
        );
        assert_eq!(
            docs.compare_exchange("org", &sid, before, json!({})).await,
            Err(Error::Conflict)
        );
    }
    create("other", "a").await.unwrap();
    assert_eq!(plans.read("org", &sid).await, Err(Error::Forbidden));
    assert_eq!(
        plans
            .compare_exchange("org", &sid, committed, json!({}))
            .await,
        Err(Error::Forbidden)
    );
    sqlx::query("DELETE FROM session_headers WHERE session_id=$1")
        .bind(&sid)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        plans
            .compare_exchange("org", &sid, committed, json!({}))
            .await,
        Err(Error::NotFound)
    );
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM session_documents WHERE session_id=$1")
            .bind(&sid)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    reopened.pool().close().await;
    assert_eq!(peer.read("org", &sid).await, Err(Error::Unavailable));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn stale_writer_cannot_target_another_incarnation_of_the_same_session() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let db = PgStore::connect(&url, 3).await.unwrap();
    db.migrate().await.unwrap();
    let sid = Uuid::new_v4().to_string();
    let plans = db.session_documents("a", "plans");
    let create = || {
        sqlx::query("INSERT INTO session_headers (tenant_id,project_id,session_id,created_at_ms,updated_at_ms) VALUES ('org','a',$1,1,1)")
            .bind(&sid).execute(db.pool())
    };
    let delete = || {
        sqlx::query("DELETE FROM session_headers WHERE tenant_id='org' AND project_id='a' AND session_id=$1")
            .bind(&sid).execute(db.pool())
    };
    create().await.unwrap();
    let empty = plans.read("org", &sid).await.unwrap();
    plans
        .compare_exchange("org", &sid, empty.revision, json!("old"))
        .await
        .unwrap();
    let old = plans.read("org", &sid).await.unwrap();
    sqlx::query(
        "INSERT INTO session_headers (tenant_id,project_id,session_id,created_at_ms,updated_at_ms)
         VALUES ('org','a',$1,1,2) ON CONFLICT (tenant_id,project_id,session_id)
         DO UPDATE SET updated_at_ms=EXCLUDED.updated_at_ms",
    )
    .bind(&sid)
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(plans.read("org", &sid).await.unwrap(), old);
    delete().await.unwrap();
    create().await.unwrap();
    let fresh = plans.read("org", &sid).await.unwrap();
    assert_eq!(
        plans
            .compare_exchange("org", &sid, empty.revision, json!("expired"))
            .await,
        Err(Error::Conflict)
    );
    plans
        .compare_exchange("org", &sid, fresh.revision, json!("fresh"))
        .await
        .unwrap();
    assert_eq!(
        plans
            .compare_exchange("org", &sid, old.revision, json!("approved"))
            .await,
        Err(Error::Conflict)
    );
    assert_eq!(
        plans.read("org", &sid).await.unwrap().value,
        Some(json!("fresh"))
    );
    delete().await.unwrap();
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn unresolved_legacy_plan_never_becomes_an_empty_document() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let db = PgStore::connect(&url, 3).await.unwrap();
    db.migrate().await.unwrap();
    let sid = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO session_headers (tenant_id,project_id,session_id,created_at_ms,updated_at_ms) VALUES ('org','a',$1,1,1), ('org','b',$1,1,1)")
        .bind(&sid).execute(db.pool()).await.unwrap();
    let plans = db.session_documents("a", "plans");
    let empty = plans.read("org", &sid).await.unwrap();
    assert_eq!(
        plans
            .protect_unresolved(std::slice::from_ref(&sid))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        plans
            .protect_unresolved(std::slice::from_ref(&sid))
            .await
            .unwrap(),
        0
    );
    let peer = PgStore::connect(&url, 2).await.unwrap();
    assert_eq!(
        peer.session_documents("a", "plans").read("org", &sid).await,
        Err(Error::Unavailable)
    );
    assert_eq!(plans.read("other", &sid).await, Err(Error::Forbidden));
    assert_eq!(
        plans
            .compare_exchange("org", &sid, empty.revision, json!("execute"))
            .await,
        Err(Error::Unavailable)
    );
    assert!(db
        .session_documents("b", "plans")
        .read("org", &sid)
        .await
        .unwrap()
        .value
        .is_none());
    assert!(db
        .session_documents("a", "todos")
        .read("org", &sid)
        .await
        .unwrap()
        .value
        .is_none());
    let other = db.session_documents("b", "plans");
    let original = other.read("org", &sid).await.unwrap();
    other
        .compare_exchange("org", &sid, original.revision, json!("confirmed"))
        .await
        .unwrap();
    assert_eq!(
        other
            .protect_unresolved(std::slice::from_ref(&sid))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        other.read("org", &sid).await.unwrap().value,
        Some(json!("confirmed"))
    );
    sqlx::query("DELETE FROM session_headers WHERE session_id=$1")
        .bind(&sid)
        .execute(db.pool())
        .await
        .unwrap();
}
