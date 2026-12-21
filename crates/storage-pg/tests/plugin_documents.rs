use agistack_core::agent::session::SessionVisibility;
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, DocumentPurpose, PluginDocument,
    SessionDocumentError as Error, SessionDocumentPort, SessionDocumentStore,
};
use agistack_storage_pg::PgStore;
use serde_json::json;
use uuid::Uuid;

fn change(before: &PluginDocument, artifact: &str, retain: Option<bool>) -> DocumentMutation {
    DocumentMutation {
        revision: before.revision,
        binding_revision: before.binding_revision,
        artifact: Some(artifact.to_owned()),
        retain,
        value: json!({"approved":artifact}),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn signed_session_documents_are_atomic_and_project_bound() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = PgStore::connect(&url, 4).await.unwrap();
    db.migrate().await.unwrap();
    let sid = Uuid::new_v4().to_string();
    let create = |tenant: &'static str, project: &'static str| {
        sqlx::query("INSERT INTO session_headers (tenant_id,project_id,session_id,created_at_ms,updated_at_ms) VALUES ($1,$2,$3,7,7)")
            .bind(tenant).bind(project).bind(&sid).execute(db.pool())
    };
    let key = DocumentAddress {
        visibility: SessionVisibility::Tenant,
        plugin: "example.panel".into(),
        session_id: sid.clone(),
        tenant: Some("org".into()),
        purpose: DocumentPurpose::Legacy("plans".into()),
    };
    let docs = db.plugin_documents("one");
    let other = db.plugin_documents("two");
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    create("org", "one").await.unwrap();
    create("org", "two").await.unwrap();
    let legacy = db.session_documents("one", "plans");
    let first = legacy.read("org", &sid).await.unwrap();
    legacy
        .compare_exchange("org", &sid, first.revision, json!({"version":7}))
        .await
        .unwrap();
    let initial = docs.read(key.clone()).await.unwrap();
    assert_eq!(initial.value, Some(json!({"version":7})));
    sqlx::query("UPDATE session_headers SET visibility='unresolved' WHERE project_id='one' AND session_id=$1")
        .bind(&sid).execute(db.pool()).await.unwrap();
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    assert_eq!(
        docs.compare_exchange(key.clone(), change(&initial, "red", Some(true)))
            .await,
        Err(Error::NotFound)
    );
    let mut private = key.clone();
    private.visibility = SessionVisibility::PluginPrivate {
        plugin_id: "example.bridge".into(),
        user_id: "owner".into(),
    };
    assert_eq!(docs.read(private.clone()).await, Err(Error::NotFound));
    sqlx::query(
        "UPDATE session_headers SET visibility=$2 WHERE project_id='one' AND session_id=$1",
    )
    .bind(&sid)
    .bind(agistack_storage_migrations::encode(&private.visibility))
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    assert_eq!(other.read(private.clone()).await, Err(Error::NotFound));
    assert_eq!(docs.read(private.clone()).await.unwrap(), initial);
    let mut stranger = private.clone();
    stranger.visibility = SessionVisibility::PluginPrivate {
        plugin_id: "example.bridge".into(),
        user_id: "stranger".into(),
    };
    assert_eq!(docs.read(stranger.clone()).await, Err(Error::NotFound));
    assert_eq!(
        docs.compare_exchange(stranger, change(&initial, "red", Some(true)))
            .await,
        Err(Error::NotFound)
    );
    sqlx::query(
        "UPDATE session_headers SET visibility='' WHERE project_id='one' AND session_id=$1",
    )
    .bind(&sid)
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(docs.read(private).await, Err(Error::NotFound));
    let mut foreign = key.clone();
    foreign.tenant = Some("other".into());
    assert_eq!(docs.read(foreign.clone()).await, Err(Error::Forbidden));
    assert_eq!(
        docs.compare_exchange(foreign, change(&initial, "red", Some(true)))
            .await,
        Err(Error::Forbidden)
    );
    let peer = PgStore::connect(&url, 2)
        .await
        .unwrap()
        .plugin_documents("one");
    let (a, b) = tokio::join!(
        docs.compare_exchange(key.clone(), change(&initial, "red", Some(true))),
        peer.compare_exchange(key.clone(), change(&initial, "blue", Some(true))),
    );
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    let live = a.or(b).unwrap();
    assert_eq!(peer.read(key.clone()).await.unwrap(), live);
    let color = live.artifact.as_deref().unwrap();
    assert!(peer.in_use(&key.plugin, color).await.unwrap());
    assert!(!other.in_use(&key.plugin, color).await.unwrap());
    let empty = other.read(key.clone()).await.unwrap();
    assert!(empty.value.is_none() && empty.artifact.is_none());
    assert_eq!(
        docs.compare_exchange(key.clone(), change(&live, "wrong", Some(false)))
            .await,
        Err(Error::Conflict)
    );
    let mut alien = key.clone();
    alien.plugin = "other.panel".into();
    alien.purpose = DocumentPurpose::Plugin("plans".into());
    let theirs = docs.read(alien).await.unwrap();
    assert!(theirs.value.is_none() && theirs.artifact.is_none());
    sqlx::query("DELETE FROM session_headers WHERE project_id='one' AND session_id=$1")
        .bind(&sid)
        .execute(db.pool())
        .await
        .unwrap();
    assert!(!peer.in_use(&key.plugin, color).await.unwrap());
    create("org", "one").await.unwrap();
    assert_eq!(
        peer.compare_exchange(
            key.clone(),
            change(
                &PluginDocument {
                    revision: first.revision,
                    ..initial
                },
                "red",
                Some(true)
            )
        )
        .await,
        Err(Error::Conflict)
    );
    create("other", "one").await.unwrap();
    assert_eq!(docs.read(key).await, Err(Error::Forbidden));
    sqlx::query("DELETE FROM session_headers WHERE session_id=$1")
        .bind(&sid)
        .execute(db.pool())
        .await
        .unwrap();
}
