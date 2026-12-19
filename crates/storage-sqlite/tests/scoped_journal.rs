use agistack_runtime::{
    journal::{JournalBatch, JournalQuery, ScopedJournal, JOURNAL_CAPABILITY},
    DeclaredPermission, EventEnvelope, EventSubscribeSpec, HostKernel, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext,
    RouteAuthMode, RuntimeResult, ScopedHostApi, ScopedIdentityPort, ZeroPrivilegePlugin,
};
use agistack_storage_sqlite::{schema::BASE_SCHEMA_V3_SQL, SqliteStore};
use async_trait::async_trait;
use rusqlite::Connection;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[tokio::test]
async fn sqlite_journal_migrates_without_replay_and_checks_storage_clock() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy.db");
    let legacy = Connection::open(&path).unwrap();
    legacy.execute_batch(BASE_SCHEMA_V3_SQL).unwrap();
    legacy.execute_batch(r#"
        PRAGMA application_id = 0x41474953;
        PRAGMA user_version = 5;
        CREATE TABLE bot_accounts_v1(tenant TEXT,owner TEXT,rev INTEGER,due INTEGER,body TEXT);
        CREATE TABLE bot_journal_v2(tenant TEXT,owner TEXT,category TEXT,seq INTEGER,channel TEXT,item TEXT,body TEXT);
        INSERT INTO bot_accounts_v1 VALUES ('org','alice',23,42,'{"jobs":{}}');
        INSERT INTO bot_accounts_v1 VALUES
          ('org','peer-acp',11,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}'),
          ('org','peer-agent',12,NULL,'{"jobs":{"j":{"phase":{"Bridge":"poll"},"task":{"state":"waiting_approval","target":"agent:x","changes":null}}}}'),
          ('org','local',13,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"bot:x"}}}}'),
          ('org','changes',14,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x","changes":[]}}}}'),
          ('org','scheduled',15,99,'{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}'),
          ('org','sent',17,NULL,'{"jobs":{"j":{"phase":{"Bridge":"approve"},"task":{"state":"waiting_approval","target":"acp:x"}}}}'),
          ('org','invalid',18,NULL,'{"state":"waiting_approval"'),
          ('org','closed',16,NULL,'{"jobs":{"j":{"phase":"Idle","task":{"state":"completed","target":"agent:x"}}}}');
        INSERT INTO bot_journal_v2 VALUES ('org','alice','receipt',17,'room','msg-1','request-1');
    "#).unwrap();
    let open = || {
        ScopedJournal::owned(
            "agistack.bot",
            Arc::new(SqliteStore::open(&path).unwrap().journal()),
        )
    };
    let journal = open();
    assert_eq!(
        journal.load("org", "alice").await.unwrap(),
        Some((23, r#"{"jobs":{}}"#.into()))
    );
    assert!(legacy
        .execute("UPDATE bot_accounts_v1 SET rev=24", [])
        .is_err());
    assert!(legacy.execute("DELETE FROM bot_journal_v2", []).is_err());
    let (batch, _) = journal.due(100, None).await.unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|(key, _)| (key.user.as_str(), key.due))
            .collect::<Vec<_>>(),
        [
            ("peer-acp", 0),
            ("peer-agent", 0),
            ("alice", 42),
            ("scheduled", 99)
        ]
    );
    let (rev, body) = journal.load("org", "peer-acp").await.unwrap().unwrap();
    assert_eq!(rev, 11);
    assert_eq!(
        body,
        r#"{"jobs":{"j":{"phase":"Idle","task":{"state":"waiting_approval","target":"acp:x"}}}}"#
    );
    // A later commit can clear the due time. Reopening must not re-index it.
    assert!(journal
        .compare_and_append(
            "org",
            "peer-acp",
            JournalBatch {
                expected_revision: rev,
                body,
                ..Default::default()
            }
        )
        .await
        .unwrap());
    let q = JournalQuery {
        category: "receipt".into(),
        channel: "room".into(),
        item: "msg-1".into(),
        through: 20,
        limit: 2,
        ..Default::default()
    };
    let receipts = journal.page("org", "alice", q).await.unwrap();
    assert_eq!(receipts[0].seq, 17);
    assert_eq!(receipts[0].body, "request-1");
    let expired = JournalBatch {
        expected_revision: 23,
        expires_at: Some(1),
        body: "stale".into(),
        ..Default::default()
    };
    assert!(!journal
        .compare_and_append("org", "alice", expired)
        .await
        .unwrap());
    let write = || {
        journal.compare_and_append(
            "org",
            "alice",
            JournalBatch {
                expected_revision: 23,
                body: "next".into(),
                ..Default::default()
            },
        )
    };
    let (first, second) = tokio::join!(write(), write());
    assert_ne!(first.unwrap(), second.unwrap());
    drop(journal);
    let journal = open();
    let (pending, _) = journal.due(0, None).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0.user, "peer-agent");
    assert_eq!(
        journal.load("org", "alice").await.unwrap(),
        Some((24, "next".into()))
    );
}

const ID: &str = "demo.journal";
const PERMISSION: &str = "demo.journal:use";

#[derive(Default)]
struct Member(AtomicBool);
impl ScopedIdentityPort for Member {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        (tenant == "org" && matches!(user, "alice" | "bob") && self.0.load(Ordering::SeqCst)).then(
            || PrincipalContext {
                tenant_id: tenant.into(),
                user_id: user.into(),
                role: "member".into(),
                email: String::new(),
                auth_method: "jwt".into(),
                permissions: Default::default(),
            },
        )
    }
}

#[derive(Default)]
struct Sample {
    scheduler: Mutex<Option<ScopedJournal>>,
    route: Arc<Mutex<Option<ScopedJournal>>>,
    received: Arc<Mutex<Vec<ScopedJournal>>>,
}
#[async_trait]
impl ZeroPrivilegePlugin for Sample {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(ID, "Sample", "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec![JOURNAL_CAPABILITY.into(), "route:register:/work".into()];
        m.permissions
            .required
            .push("event:subscribe:demo.result".into());
        m.events.subscribes.push(EventSubscribeSpec {
            topic: "demo.result".into(),
            description: String::new(),
        });
        m.permissions.declares.push(DeclaredPermission {
            id: PERMISSION.into(),
            description: "Use journal".into(),
            default_roles: vec!["member".into()],
        });
        m.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: "POST".into(),
            path: "/work".into(),
            description: "Test work".into(),
            auth: RouteAuthMode::Required,
            permission: Some(PERMISSION.into()),
            request_schema: None,
            response_schema: None,
        });
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.scheduler.lock().unwrap() = Some(host.journal(PERMISSION)?);
        let received = self.received.clone();
        host.events_subscribe_with_journal("demo.result", "*", PERMISSION, move |_, journal| {
            received.lock().unwrap().push(journal);
            async {}
        })?;
        let capture = self.route.clone();
        host.routes_register_journal("POST", "/work", move |_, j| {
            *capture.lock().unwrap() = Some(j);
            async { PluginHttpResponse::ok_json(&true) }
        })
    }
}

#[tokio::test]
async fn subscribed_journal_requires_matching_live_execution_and_ignores_payload_identity() {
    let kernel = HostKernel::new("test");
    let db = SqliteStore::open_in_memory().unwrap();
    let member = Arc::new(Member(AtomicBool::new(true)));
    kernel.attach_identity_port(member.clone());
    kernel.attach_journal_port(Arc::new(db.journal()));
    let sample = Arc::new(Sample::default());
    kernel
        .mount_plugin(sample.clone(), None, None)
        .await
        .unwrap();
    let alice = member.principal_for("org", "alice").unwrap();
    let bob = member.principal_for("org", "bob").unwrap();
    let event = |p: &PrincipalContext| {
        EventEnvelope::new(
            "demo.result",
            "demo.producer",
            p,
            serde_json::json!({"tenant_id":"other", "user_id":"bob"}),
        )
    };
    let bus = kernel.events();
    let binding = bus.bind_execution(kernel.scope(), &alice).unwrap();
    // A valid member in the envelope does not authorize a standalone publication.
    bus.publish(event(&alice)).await;
    binding
        .run(async {
            bus.publish(event(&bob)).await;
            let mut forged = event(&alice);
            forged.caller_role = "owner".into();
            bus.publish(forged).await;
            let mut forged = event(&alice);
            forged.caller_superadmin = true;
            bus.publish(forged).await;
            let mut forged = event(&alice);
            forged.caller_auth_method = "none".into();
            bus.publish(forged).await;
            member.0.store(false, Ordering::SeqCst);
            bus.publish(event(&alice)).await;
            member.0.store(true, Ordering::SeqCst);
            assert!(sample.received.lock().unwrap().is_empty());
            // A bridge forwards the event bus identity rather than the original JWT.
            bus.publish(event(&event(&alice).to_principal())).await;
        })
        .await;
    let ticket = sample.received.lock().unwrap().pop().unwrap();
    assert!(ticket.load("org", "bob").await.is_err());
    assert!(ticket.load("other", "alice").await.is_err());
    assert!(ticket
        .compare_and_append(
            "org",
            "alice",
            JournalBatch {
                body: "accepted".into(),
                ..Default::default()
            }
        )
        .await
        .unwrap());
    assert_eq!(
        ticket.load("org", "alice").await.unwrap(),
        Some((1, "accepted".into()))
    );
    member.0.store(false, Ordering::SeqCst);
    assert!(ticket.load("org", "alice").await.is_err());
    kernel.dispose().await;
}

#[tokio::test]
async fn scoped_journal_issues_authenticated_tickets_and_skips_revoked_pages() {
    let kernel = HostKernel::new("test");
    let db = SqliteStore::open_in_memory().unwrap();
    let member = Arc::new(Member::default());
    member.0.store(true, Ordering::SeqCst);
    kernel.attach_identity_port(member.clone());
    kernel.attach_journal_port(Arc::new(db.journal()));
    let sample = Arc::new(Sample::default());
    kernel
        .mount_plugin(sample.clone(), None, None)
        .await
        .unwrap();
    let scheduler = sample.scheduler.lock().unwrap().clone().unwrap();
    assert!(scheduler.load("org", "alice").await.is_err());
    let route = kernel
        .routes()
        .match_route(ID, "POST", "/work")
        .unwrap()
        .handler;
    let req = PluginHttpRequest {
        method: "POST".into(),
        plugin_id: ID.into(),
        relative_path: "/work".into(),
        full_path: String::new(),
        path_params: Default::default(),
        query: Default::default(),
        headers: Default::default(),
        body: br#"{"user":"mallory","tenant":"other"}"#.to_vec(),
        principal: member.principal_for("org", "alice").unwrap(),
        trace_id: String::new(),
    };
    let mut forged = req.clone();
    forged.principal.role = "owner".into();
    assert_eq!(route(forged).await.status, 403);
    assert_eq!(route(req).await.status, 200);
    let request = sample.route.lock().unwrap().clone().unwrap();
    assert!(request.load("org", "mallory").await.is_err());
    assert!(request.load("another", "alice").await.is_err());
    assert!(request.due(42, None).await.is_err());
    let seed = ScopedJournal::owned(ID, Arc::new(db.journal()));
    for n in 0..128 {
        seed.compare_and_append(
            "org",
            &format!("revoked-{n}"),
            JournalBatch {
                due: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    request
        .compare_and_append(
            "org",
            "alice",
            JournalBatch {
                due: Some(42),
                body: "ok".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (empty, cursor) = scheduler.due(42, None).await.unwrap();
    assert!(empty.is_empty());
    assert!(cursor.is_some());
    let (mut work, _) = scheduler.due(42, cursor).await.unwrap();
    let (_, ticket) = work.pop().unwrap();
    assert_eq!(
        ticket.load("org", "alice").await.unwrap(),
        Some((1, "ok".into()))
    );
    assert!(ticket.load("other", "alice").await.is_err());
    member.0.store(false, Ordering::SeqCst);
    assert!(ticket.load("org", "alice").await.is_err());
    assert!(request.load("org", "alice").await.is_err());
    member.0.store(true, Ordering::SeqCst);
    kernel.unload_plugin(ID, false).await.unwrap();
    kernel.mount_plugin(sample, None, None).await.unwrap();
    assert!(ticket.load("org", "alice").await.is_err());
    assert!(request.load("org", "alice").await.is_err());
    assert!(scheduler.due(42, None).await.is_err());
    kernel.dispose().await;
}
