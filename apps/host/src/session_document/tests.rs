use super::*;
use agistack_core::agent::session::{SessionHeader, SessionPersistencePort};
use agistack_runtime::{DeclaredPermission, SessionInvocation};
use agistack_storage_sqlite::SqliteStore;

const PLUGIN: &str = "example.panel";

async fn create(db: &SqliteStore) {
    db.sessions()
        .write_header(&SessionHeader {
            session_id: "same".into(),
            tenant_id: "org".into(),
            created_at_ms: 7,
            updated_at_ms: 7,
            visibility: Default::default(),
            format_version: 3,
            parent_session_id: None,
            inherited_event_count: 0,
            agent_preset: None,
            title: None,
            workspace_root: None,
            workspace_binding: None,
            pinned: false,
            archived: false,
        })
        .await
        .unwrap();
}

fn setup(identity: Option<Arc<dyn ScopedIdentityPort>>) -> (SqliteStore, HostKernel) {
    let db = SqliteStore::open_in_memory().unwrap();
    let kernel = HostKernel::new("cloud");
    register_authority(&kernel, Arc::new(db.plugin_documents()), identity, None).unwrap();
    for plugin in [PLUGIN, "agistack.agent-runtime"] {
        kernel
            .permissions()
            .set_plugin_grants(plugin, [CAPABILITY.to_owned()]);
        kernel.permissions().register_declared_permissions(
            plugin,
            &[
                DeclaredPermission {
                    id: format!("{plugin}:read"),
                    description: String::new(),
                    default_roles: vec!["viewer".into(), "member".into()],
                },
                DeclaredPermission {
                    id: format!("{plugin}:write"),
                    description: String::new(),
                    default_roles: vec!["member".into()],
                },
            ],
            kernel.context().effects(),
        );
    }
    (db, kernel)
}

async fn request(
    kernel: &HostKernel,
    principal: &PrincipalContext,
    payload: Value,
    invocation: &SessionInvocation,
) -> Value {
    let event = EventEnvelope::new(SESSION_DOCUMENT, PLUGIN, principal, payload);
    invocation
        .run(kernel.events().request_to("host", event))
        .await
        .unwrap()
}

#[tokio::test]
async fn document_host_rechecks_authority_before_return_or_mutation() {
    let (db, kernel) = setup(None);
    let p = agistack_harness::event_bridge::session_tool_principal("org", "same");
    let port = kernel.session_artifacts().unwrap();
    assert!(matches!(
        port.pinned(PLUGIN, &p, "same").await,
        Err(RuntimeError::PluginNotFound { .. })
    ));
    create(&db).await;
    let (incarnation, artifact) = port.pinned(PLUGIN, &p, "same").await.unwrap();
    assert!(artifact.is_none());
    let invoke = SessionInvocation {
        plugin: PLUGIN.into(),
        session_id: "same".into(),
        incarnation,
        artifact: "red".into(),
    };
    let read = json!({"op":"read","session_id":"same","document":"plans"});
    let before = request(&kernel, &p, read.clone(), &invoke).await;
    assert_eq!(before["status"], 200);
    assert_eq!(before["can_write"], true);
    assert_eq!(before["owner"], "org");
    assert_eq!(before["session_created_at_ms"], 7);
    let write = json!({"op":"cas","session_id":"same","document":"plans","retain":true,"revision":before["revision"],"value":{"private":"do not log"}});
    let viewer = PrincipalContext {
        role: "viewer".into(),
        user_id: "viewer".into(),
        auth_method: "jwt".into(),
        ..p.clone()
    };
    assert_eq!(
        request(&kernel, &viewer, read.clone(), &invoke).await["can_write"],
        false
    );
    assert_eq!(
        request(&kernel, &viewer, write.clone(), &invoke).await["status"],
        403
    );
    let forged = agistack_harness::event_bridge::session_tool_principal("org", "different");
    assert_eq!(
        request(&kernel, &forged, read.clone(), &invoke).await["status"],
        403
    );
    let other = agistack_harness::event_bridge::session_tool_principal("other", "same");
    assert_eq!(
        request(&kernel, &other, read.clone(), &invoke).await["status"],
        403
    );
    let mut forged = write.clone();
    forged["artifact"] = json!("blue");
    assert_eq!(request(&kernel, &p, forged, &invoke).await["status"], 403);
    let saved = request(&kernel, &p, write.clone(), &invoke).await;
    assert_eq!(saved["status"], 200);
    assert_eq!(saved["artifact"], "red");
    assert!(
        !serde_json::to_string(&kernel.events().recent_events(None, 128))
            .unwrap()
            .contains("do not log")
    );
    assert_ne!(saved["operation_id"], before["operation_id"]);
    assert!(port.in_use(PLUGIN, "red").await.unwrap());
    assert_eq!(request(&kernel, &p, write, &invoke).await["status"], 409);
    let blue = SessionInvocation {
        artifact: "blue".into(),
        ..invoke.clone()
    };
    assert_eq!(
        request(&kernel, &p, read.clone(), &blue).await["status"],
        409
    );
    db.sessions().delete_session("same").await.unwrap();
    create(&db).await;
    assert_eq!(
        request(&kernel, &p, read.clone(), &invoke).await["status"],
        409
    );
    kernel.permissions().revoke_plugin_grants(PLUGIN);
    assert_eq!(request(&kernel, &p, read, &invoke).await["status"], 403);
    kernel.dispose().await;
}

#[tokio::test]
async fn revoked_membership_between_read_and_write_blocks_the_commit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Identity(PrincipalContext, AtomicUsize);
    impl ScopedIdentityPort for Identity {
        fn principal_for(&self, _: &str, _: &str) -> Option<PrincipalContext> {
            let remaining = self
                .1
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            remaining.ok().map(|_| self.0.clone())
        }
    }
    let principal = PrincipalContext {
        tenant_id: "org".into(),
        user_id: "person".into(),
        role: "member".into(),
        auth_method: "jwt".into(),
        permissions: Default::default(),
        email: String::new(),
    };
    let identity = Arc::new(Identity(principal.clone(), AtomicUsize::new(16)));
    let (db, kernel) = setup(Some(identity.clone()));
    create(&db).await;
    let port = kernel.session_artifacts().unwrap();
    let (incarnation, _) = port.pinned(PLUGIN, &principal, "same").await.unwrap();
    let invocation = SessionInvocation {
        plugin: PLUGIN.into(),
        session_id: "same".into(),
        incarnation,
        artifact: "red".into(),
    };
    let read = json!({"op":"read","session_id":"same","document":"todos"});
    let before = request(&kernel, &principal, read.clone(), &invocation).await;
    assert_eq!(before["status"], 200);
    let write = json!({"op":"cas","session_id":"same","document":"todos",
        "revision":before["revision"],"retain":true,"value":["should not persist"]});
    identity.1.store(1, Ordering::SeqCst);
    assert_eq!(
        request(&kernel, &principal, write, &invocation).await["status"],
        403
    );
    assert!(port.pinned(PLUGIN, &principal, "same").await.is_err());
    assert!(!port.in_use(PLUGIN, "red").await.unwrap());
    identity.1.store(1, Ordering::SeqCst);
    assert_eq!(
        request(&kernel, &principal, read.clone(), &invocation).await,
        json!({"status":403})
    );
    identity.1.store(2, Ordering::SeqCst);
    let after = request(&kernel, &principal, read, &invocation).await;
    assert_eq!(after["status"], 200);
    assert_eq!(after["revision"], before["revision"]);
    kernel.dispose().await;
}

#[tokio::test]
async fn legacy_and_signed_packages_share_data_but_not_an_active_pin() {
    let db = SqliteStore::open_in_memory().unwrap();
    create(&db).await;
    let store = Arc::new(db.plugin_documents());
    let legacy = legacy_document(store.clone(), "todos");
    let plugin = agistack_plan_todo::PLUGIN_ID;
    let key = DocumentAddress {
        tenant: Some("org".into()),
        plugin: plugin.into(),
        session_id: "same".into(),
        purpose: legacy::purpose(plugin, "todos"),
    };
    let before = legacy.read("org", "same").await.unwrap();
    legacy
        .compare_exchange("org", "same", before.revision, json!([{"id":"old"}]))
        .await
        .unwrap();
    let prior = store.read(key.clone()).await.unwrap();
    assert_eq!(prior.value, Some(json!([{"id":"old"}])));
    let change = |row: &PluginDocument, retain| DocumentMutation {
        revision: row.revision,
        binding_revision: row.binding_revision,
        artifact: Some("red".into()),
        retain: Some(retain),
        value: json!([{"id":"new"}]),
    };
    let pinned = store
        .compare_exchange(key.clone(), change(&prior, true))
        .await
        .unwrap();
    assert_eq!(legacy.read("org", "same").await, Err(Error::Conflict));
    assert_eq!(
        legacy
            .compare_exchange("org", "same", pinned.revision, json!([]))
            .await,
        Err(Error::Conflict)
    );
    let after = store
        .compare_exchange(key, change(&pinned, false))
        .await
        .unwrap();
    assert_eq!(legacy.read("org", "same").await.unwrap().value, after.value);
}
