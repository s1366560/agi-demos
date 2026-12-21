use crate::SqliteStore;
use agistack_core::agent::session::SessionVisibility;
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, DocumentPurpose, PluginDocument,
    SessionDocumentError as Error, SessionDocumentStore,
};
use serde_json::json;

fn address(plugin: &str, purpose: &str) -> DocumentAddress {
    DocumentAddress {
        visibility: SessionVisibility::Tenant,
        plugin: plugin.into(),
        session_id: "same".into(),
        tenant: Some("org".into()),
        purpose: DocumentPurpose::Plugin(purpose.into()),
    }
}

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
async fn session_and_plugin_fences_survive_restart_replacement_and_competing_writers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("docs.sqlite");
    let db = SqliteStore::open(&path).unwrap();
    let docs = db.plugin_documents();
    let key = address("demo.panel", "plans");
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    let create = || {
        db.db.writer().lock().unwrap().execute_batch(
        "INSERT INTO session_headers(session_id,tenant_id,created_at_ms,updated_at_ms) VALUES('same','org',10,10)"
    ).unwrap()
    };
    create();
    let mut foreign = key.clone();
    foreign.tenant = Some("other".into());
    let first = docs.read(key.clone()).await.unwrap();
    assert_eq!(first.created_at_ms, 10);
    assert_eq!(first.owner, "org");
    assert!(first.value.is_none());
    let visibility = |visibility: &str| {
        db.db
            .writer()
            .lock()
            .unwrap()
            .execute(
                "UPDATE session_headers SET visibility=?1 WHERE session_id='same'",
                [visibility],
            )
            .unwrap();
    };
    visibility("unresolved");
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    assert_eq!(
        docs.compare_exchange(key.clone(), change(&first, "a", Some(true)))
            .await,
        Err(Error::NotFound)
    );
    let mut private = key.clone();
    private.visibility = SessionVisibility::PluginPrivate {
        plugin_id: "example.bridge".into(),
        user_id: "owner".into(),
    };
    assert_eq!(docs.read(private.clone()).await, Err(Error::NotFound));
    visibility(&agistack_storage_migrations::encode(&private.visibility));
    assert_eq!(docs.read(key.clone()).await, Err(Error::NotFound));
    assert_eq!(docs.read(private.clone()).await.unwrap(), first);
    for (bridge, user) in [("example.other", "owner"), ("example.bridge", "stranger")] {
        let mut wrong = private.clone();
        wrong.visibility = SessionVisibility::PluginPrivate {
            plugin_id: bridge.into(),
            user_id: user.into(),
        };
        assert_eq!(docs.read(wrong.clone()).await, Err(Error::NotFound));
        assert_eq!(
            docs.compare_exchange(wrong, change(&first, "a", Some(true)))
                .await,
            Err(Error::NotFound)
        );
    }
    visibility("");
    assert_eq!(docs.read(private).await, Err(Error::NotFound));
    assert_eq!(docs.read(foreign.clone()).await, Err(Error::Forbidden));
    assert_eq!(
        docs.compare_exchange(foreign, change(&first, "a", Some(true)))
            .await,
        Err(Error::Forbidden)
    );
    let peer = SqliteStore::open(&path).unwrap().plugin_documents();
    let (a, b) = tokio::join!(
        docs.compare_exchange(key.clone(), change(&first, "a", Some(true))),
        peer.compare_exchange(key.clone(), change(&first, "b", Some(true))),
    );
    assert!(matches!(
        (&a, &b),
        (Ok(_), Err(Error::Conflict)) | (Err(Error::Conflict), Ok(_))
    ));
    let pinned = a.or(b).unwrap();
    let artifact = pinned.artifact.as_deref().unwrap();
    assert_eq!(peer.read(key.clone()).await.unwrap(), pinned);
    assert!(docs.in_use("demo.panel", artifact).await.unwrap());
    assert!(!docs.in_use("demo.foreign", artifact).await.unwrap());
    assert!(peer
        .read(address("demo.foreign", "plans"))
        .await
        .unwrap()
        .value
        .is_none());
    let todos = address("demo.panel", "todos");
    let sibling = peer.read(todos.clone()).await.unwrap();
    assert_eq!(sibling.artifact, pinned.artifact);
    assert!(sibling.value.is_none());
    assert_eq!(
        docs.compare_exchange(key.clone(), change(&pinned, "other", Some(false)))
            .await,
        Err(Error::Conflict)
    );
    docs.compare_exchange(key.clone(), change(&pinned, artifact, Some(false)))
        .await
        .unwrap();
    assert!(!peer.in_use("demo.panel", artifact).await.unwrap());
    assert_eq!(
        peer.compare_exchange(todos, change(&sibling, artifact, None))
            .await,
        Err(Error::Conflict)
    );
    db.db
        .writer()
        .lock()
        .unwrap()
        .execute_batch("DELETE FROM session_headers WHERE session_id='same'")
        .unwrap();
    assert_eq!(peer.read(key.clone()).await, Err(Error::NotFound));
    create();
    let fresh = docs.read(key.clone()).await.unwrap();
    assert!(fresh.value.is_none());
    assert_ne!(fresh.revision.generation, first.revision.generation);
    assert_eq!(
        docs.compare_exchange(key, change(&first, "stale", Some(true)))
            .await,
        Err(Error::Conflict)
    );
}

#[tokio::test]
async fn only_legacy_documents_with_an_existing_session_are_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.pragma_update(None, "application_id", crate::AGISTACK_APPLICATION_ID)
            .unwrap();
        db.execute_batch(crate::schema::BASE_SCHEMA_V3_SQL).unwrap();
        db.execute_batch(r#"PRAGMA user_version=3;
        INSERT INTO session_headers(session_id,tenant_id,created_at_ms,updated_at_ms) VALUES('same','org',10,10);
        INSERT INTO session_plans VALUES('same','plan',7,'name','body','pending_approval',18);
        INSERT INTO session_todos VALUES('same','[{"id":"a"}]',19);
        INSERT INTO session_todos VALUES('orphan','[{"id":"other"}]',19);"#).unwrap();
    }
    let db = SqliteStore::open(&path).unwrap();
    let docs = db.plugin_documents();
    let mut key = address("demo.panel", "plans");
    assert!(docs.read(key.clone()).await.unwrap().value.is_none());
    key.purpose = DocumentPurpose::Legacy("plans".into());
    let snapshot = docs.read(key.clone()).await.unwrap();
    let plan = snapshot.value.as_ref().unwrap();
    assert_eq!(plan["mode"], "plan");
    assert_eq!(plan["plan"]["version"], 7);
    assert_eq!(plan["plan"]["status"], "pending_approval");
    assert_eq!(db.state().restricted_plan_sessions().unwrap(), ["same"]);
    let mut approved = change(&snapshot, "red", Some(false));
    approved.value = json!({"mode":"execute","plan":{"status":"approved"}});
    let terminal = docs.compare_exchange(key.clone(), approved).await.unwrap();
    assert!(db.state().restricted_plan_sessions().unwrap().is_empty());
    let mut pending = change(&terminal, "red", Some(true));
    pending.value = json!({"mode":"execute","outbox":{"status":"pending"}});
    docs.compare_exchange(key.clone(), pending).await.unwrap();
    assert_eq!(db.state().restricted_plan_sessions().unwrap(), ["same"]);
    key.purpose = DocumentPurpose::Legacy("todos".into());
    assert_eq!(
        docs.read(key.clone()).await.unwrap().value.unwrap(),
        json!([{"id":"a"}])
    );
    db.db.writer().lock().unwrap().execute_batch("INSERT INTO session_headers(session_id,tenant_id,created_at_ms,updated_at_ms) VALUES('orphan','org',10,10)").unwrap();
    key.session_id = "orphan".into();
    assert!(docs.read(key).await.unwrap().value.is_none());
}
