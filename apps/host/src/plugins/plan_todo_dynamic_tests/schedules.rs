//! Two Hosts with independent schedulers, runtimes and SQL pools. Only the
//! journal, project and session database are shared.
use super::*;
use crate::wiring::schedule::ScheduleJournal;
use agistack_orchestration_plugin::{OrchestrationFactory, ScheduleLedger, PLUGIN_ID as ORCH};
use agistack_runtime::{
    PluginFactory, PluginManifestV2, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_storage_pg::PgStore;
use std::time::Duration;

async fn node(store: &PgStore, project: &str) -> (HostKernel, OrchestrationFactory) {
    let kernel = HostKernel::new("cloud");
    kernel.events().set_emit_spawner(|task| {
        tokio::spawn(task);
    });
    kernel.attach_journal_port(Arc::new(store.journal()));
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(store.multi_tenant_sessions(project)),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let factory = OrchestrationFactory::with_documents(
        Arc::new(store.session_documents(project, "goals")),
        None,
    )
    .with_ledger(Arc::new(ScheduleJournal::new(
        Arc::new(store.journal()),
        project.into(),
    )));
    for plugin in [
        TestLlmCapabilityFactory::passthrough().build(),
        Arc::new(test_agent(
            harness,
            PermissionPreset::FullAccess.as_str().into(),
        )),
        factory.build(),
    ] {
        kernel.mount_plugin(plugin, None, None).await.unwrap();
    }
    (kernel, factory)
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn pg_schedule_workers_share_one_occurrence_across_hosts_and_restart() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let a = PgStore::connect(&url, 4).await.unwrap();
    a.migrate().await.unwrap();
    let b = PgStore::connect(&url, 4).await.unwrap();
    let project = uuid::Uuid::new_v4().to_string();
    let (x, _) = node(&a, &project).await;
    let (y, _) = node(&b, &project).await;
    let member = PrincipalContext {
        tenant_id: "team".into(),
        role: "member".into(),
        user_id: "member".into(),
        permissions: x.permissions().effective_permissions_for_role("member"),
        auth_method: "jwt".into(),
        email: String::new(),
    };
    let (status, session) = call_route(
        &x,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        member.clone(),
        Some(json!({"title":"PG schedule"})),
    )
    .await;
    assert_eq!(status, 200, "{session}");
    let sid = session["session_id"].as_str().unwrap();
    let (status, schedule) = call_route(
        &x,
        ORCH,
        "POST",
        "/schedules",
        member.clone(),
        Some(json!({"scope_id":sid,"kind":"after","after_seconds":2,"title":"once"})),
    )
    .await;
    assert_eq!(status, 200, "{schedule}");
    let (_, rows) = call_route(&y, ORCH, "GET", "/schedules", member.clone(), None).await;
    assert_eq!(rows[0]["id"], schedule["id"]);
    let mut foreign = member.clone();
    foreign.tenant_id = "elsewhere".into();
    assert_eq!(
        call_route(&y, ORCH, "GET", "/schedules", foreign, None)
            .await
            .1,
        json!([])
    );
    let ledger = ScheduleJournal::new(Arc::new(b.journal()), project.clone());
    let id = schedule["id"].as_str().unwrap();
    let mut settled = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(175)).await;
        let (_, raw) = ledger.load().await.unwrap().unwrap();
        let state: Value = serde_json::from_str(&raw).unwrap();
        if state["records"][id]["active"] == false && state["pending"] == json!({}) {
            settled = true;
            break;
        }
    }
    assert!(settled, "occurrence did not reach a terminal receipt");
    x.dispose().await;
    y.dispose().await;
    let (z, _) = node(&a, &project).await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let events = b
        .multi_tenant_sessions(&project)
        .load_events(sid)
        .await
        .unwrap();
    let messages=events.iter().filter(|e|matches!(&e.payload,SessionEventPayload::UserMessage{message_id,..} if message_id.starts_with("op-sched-"))).count();
    assert_eq!(messages, 1);
    z.dispose().await;
}

// The signed package E2E changes the Wasm bytes. This in-process test uses
// native version labels to exercise the very same shared writer election.
struct Version(Arc<dyn ZeroPrivilegePlugin>, &'static str);
#[async_trait]
impl ZeroPrivilegePlugin for Version {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = self.0.manifest();
        m.version = self.1.into();
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.activate(host).await
    }
}

async fn create(kernel: &HostKernel) -> u16 {
    call_route(
        kernel,
        ORCH,
        "POST",
        "/schedules",
        PrincipalContext::system(),
        Some(json!({"title":"later","kind":"after","after_seconds":3600})),
    )
    .await
    .0
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn pg_schedule_publication_fences_a_retired_host_and_its_restart() {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let a = PgStore::connect(&url, 4).await.unwrap();
    a.migrate().await.unwrap();
    let b = PgStore::connect(&url, 4).await.unwrap();
    let project = uuid::Uuid::new_v4().to_string();
    let (x, factory) = node(&a, &project).await;
    let (y, _) = node(&b, &project).await;
    assert_eq!(create(&x).await, 200);
    assert_eq!(create(&y).await, 200);
    x.unload_plugin(ORCH, false).await.unwrap();
    x.mount_plugin(Arc::new(Version(factory.build(), "0.3.2")), None, None)
        .await
        .unwrap();
    assert_eq!(create(&x).await, 200);
    assert_eq!(create(&y).await, 409);
    y.dispose().await;
    let (stale, _) = node(&b, &project).await;
    assert_eq!(create(&stale).await, 409);
    assert_eq!(create(&x).await, 200);
    x.unload_plugin(ORCH, false).await.unwrap();
    x.mount_plugin(factory.build(), None, None).await.unwrap();
    assert_eq!(create(&x).await, 200);
    x.dispose().await;
    stale.dispose().await;
}

#[tokio::test]
async fn schedule_storage_denial_is_audited_for_the_actual_caller() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteStore::open(&dir.path().join("grants.db")).unwrap();
    let kernel = HostKernel::new("desktop");
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(db.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let factory = OrchestrationFactory::new(None, None).with_ledger(Arc::new(
        ScheduleJournal::new(Arc::new(db.journal()), "project".into()),
    ));
    for plugin in [
        TestLlmCapabilityFactory::passthrough().build(),
        Arc::new(test_agent(
            harness,
            PermissionPreset::FullAccess.as_str().into(),
        )),
        factory.build(),
    ] {
        kernel.mount_plugin(plugin, None, None).await.unwrap();
    }
    let grants = kernel.permissions().plugin_grants(ORCH);
    kernel
        .permissions()
        .set_plugin_grants(ORCH, grants.into_iter().filter(|p| p != "storage:kv:self"));
    let mut actor = PrincipalContext::system();
    actor.tenant_id = "org-a".into();
    let (status, _) = call_route(
        &kernel,
        ORCH,
        "POST",
        "/schedules",
        actor,
        Some(json!({"title":"blocked","kind":"after","after_seconds":999})),
    )
    .await;
    assert_eq!(status, 403);
    assert!(kernel
        .permissions()
        .audit_log(100)
        .iter()
        .any(|e| !e.allowed
            && e.plugin_id == ORCH
            && e.tenant_id == "org-a"
            && e.capability == "storage:kv:self"));
    kernel.dispose().await;
}

#[tokio::test]
async fn unresolved_delivery_blocks_only_its_own_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let db = SqliteStore::open(&dir.path().join("pending.db")).unwrap();
    let kernel = HostKernel::new("desktop");
    let ledger = Arc::new(ScheduleJournal::new(
        Arc::new(db.journal()),
        "project".into(),
    ));
    let factory = OrchestrationFactory::new(None, None).with_ledger(ledger.clone());
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(db.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    for plugin in [
        TestLlmCapabilityFactory::passthrough().build(),
        Arc::new(test_agent(
            harness,
            PermissionPreset::FullAccess.as_str().into(),
        )),
        factory.build(),
    ] {
        kernel.mount_plugin(plugin, None, None).await.unwrap();
    }

    assert_eq!(create(&kernel).await, 200);
    assert_eq!(create(&kernel).await, 200);
    assert_eq!(create(&kernel).await, 200);
    let (rev, raw) = ledger.load().await.unwrap().unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    let ids: Vec<_> = state["records"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for id in &ids {
        state["records"][id]["next_fire_at_ms"] = json!(1);
    }
    let blocked = &ids[0];
    let legacy = &ids[1];
    let ready = &ids[2];
    kernel
        .storage_port()
        .unwrap()
        .set_value(
            state["owners"][legacy]["owner_tenant_id"].as_str().unwrap(),
            ORCH,
            "schedule_unconfirmed:legacy",
            json!({"schedule_id":legacy,"session_id":"legacy","due_ms":0}),
        )
        .await
        .unwrap();
    state["pending"]["sched-first"] = json!({
        "operation_id":"sched-first", "tenant":state["owners"][blocked]["owner_tenant_id"],
        "session_id":format!("sched-{blocked}"), "schedule_id":blocked, "due_ms":0,
        "require_existing":false,"message":"prior","title":"prior","retry_at_ms":i64::MAX
    });
    assert!(ledger
        .commit(rev, state.to_string(), None, Arc::new(|| true))
        .await
        .unwrap());
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (_, raw) = ledger.load().await.unwrap().unwrap();
        state = serde_json::from_str(&raw).unwrap();
        if state["records"][ready]["active"] == false {
            break;
        }
    }
    assert_eq!(state["records"][ready]["active"], false);
    assert_eq!(state["records"][legacy]["next_fire_at_ms"], 1);
    assert_eq!(state["records"][blocked]["next_fire_at_ms"], 1);
    assert_eq!(
        state["pending"]["sched-first"]["schedule_id"],
        blocked.as_str()
    );
    kernel.dispose().await;
}
