//! Two hosts with disjoint local state, the same project and one shared journal.
use super::*;
use crate::plugins::{
    orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH},
    workflows::{WorkflowsFactory, WORKFLOWS_PLUGIN_ID as WF},
};
use agistack_storage_pg::PgStore;

struct Identity;
impl agistack_runtime::ScopedIdentityPort for Identity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        ["member", "superadmin"]
            .into_iter()
            .map(|role| make_principal(tenant, role))
            .find(|p| p.user_id == user)
    }
}

struct Instance {
    _manager: Arc<PluginManager>,
    kernel: HostKernel,
    runtime: Arc<HarnessRuntime>,
    _dir: tempfile::TempDir,
}

impl Instance {
    async fn new(pg: &PgStore, project: &str, workspace: &Path) -> Self {
        Self::with_model(pg, project, workspace, Arc::new(LocalEchoModel)).await
    }
    async fn with_model(
        pg: &PgStore,
        project: &str,
        workspace: &Path,
        model: Arc<dyn SurfaceModelPort>,
    ) -> Self {
        Self::boot(pg, project, workspace, model, None, false).await
    }
    async fn boot(
        pg: &PgStore,
        project: &str,
        workspace: &Path,
        model: Arc<dyn SurfaceModelPort>,
        sqlite: Option<&SqliteStore>,
        legacy: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("cloud");
        if !legacy {
            kernel.attach_journal_port(Arc::new(pg.journal()));
        }
        if let Some(db) = sqlite {
            kernel.attach_storage_port(Arc::new(crate::adapters::SqliteScopedStorageAdapter::new(
                db.state(),
            )));
        }
        kernel.attach_identity_port(Arc::new(Identity));
        let runtime = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(pg.multi_tenant_sessions(project)),
            model,
        )
        .with_event_bus(kernel.events().clone())
        .into_arc();
        let pm = PluginManager::new(
            "cloud",
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            runtime.clone(),
            "full_access".into(),
        )));
        pm.register_native_plugin(Arc::new(WorkflowsFactory::new(workspace.to_owned(), None)));
        pm.register_native_plugin(Arc::new(OrchestrationFactory::new(
            None,
            sqlite.map(|db| {
                Arc::new(crate::wiring::SqliteScheduleAdapter(db.schedules()))
                    as Arc<dyn agistack_orchestration_contracts::SchedulePersistencePort>
            }),
        )));
        pm.bootstrap_all(&[
            LLM_PLUGIN_ID.into(),
            AGENT_RUNTIME_PLUGIN_ID.into(),
            WF.into(),
            ORCH.into(),
        ])
        .await;
        if legacy {
            // Exercise the former local scheduler with a PG-backed Agent operation.
            kernel.attach_journal_port(Arc::new(pg.journal()));
        }
        let instance = Self {
            kernel,
            runtime,
            _manager: pm,
            _dir: dir,
        };
        let (status, reply) = instance
            .post(
                WF,
                "/workflows",
                make_principal(project, "superadmin"),
                json!({
                    "id":"handoff","name":"Handoff","steps":[
                        {"kind":"approval_gate","id":"gate","prompt":"Check"},
                        {"kind":"agent_prompt","id":"finish","prompt":"once"}
                    ]
                }),
            )
            .await;
        assert_eq!(status, 200, "{reply}");
        instance
    }
    async fn post(
        &self,
        plugin: &str,
        path: &str,
        p: PrincipalContext,
        body: Value,
    ) -> (u16, Value) {
        call_route(
            &self.kernel,
            plugin,
            "POST",
            path,
            BTreeMap::new(),
            p,
            Some(body),
        )
        .await
    }
}

#[tokio::test]
#[ignore = "requires disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_workflow_and_schedule_cross_host_handoff() {
    let url = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").unwrap();
    let pg = PgStore::connect(&url, 8).await.unwrap();
    pg.migrate().await.unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let project = format!("test-{}", uuid::Uuid::new_v4().simple());
    let p = make_principal(&project, "member");
    let first = Instance::new(&pg, &project, workspace.path()).await;
    let path = "/workflows/handoff/run";
    let (status, run) = first.post(WF, path, p.clone(), json!({})).await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["status"], "awaiting_approval");
    let sid = run["session_id"].as_str().unwrap();
    let gate: Value = serde_json::from_str(run["steps"][0]["output"].as_str().unwrap()).unwrap();
    let body = json!({"session_id":sid,"decision":{"run_id":run["run_id"],"approval_call_id":gate["approval_call_id"],"approve":true}});
    let (status, schedule) = first
        .post(
            ORCH,
            "/schedules",
            p.clone(),
            json!({"scope_id":sid,"title":"once","kind":"after","after_seconds":2}),
        )
        .await;
    assert_eq!(status, 200, "{schedule}");
    assert!(schedule["id"].as_str().unwrap().starts_with("shared-"));
    first.kernel.dispose().await;
    drop(first);
    let second = Instance::new(&pg, &project, workspace.path()).await;
    let third = Instance::new(&pg, &project, workspace.path()).await;
    let (a, b) = tokio::join!(
        second.post(WF, path, p.clone(), body.clone()),
        third.post(WF, path, p, body)
    );
    assert!(matches!((a.0, b.0), (200, 409) | (409, 200)), "{a:?} {b:?}");
    let mut inputs = vec![];
    for _ in 0..80 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        inputs = second
            .runtime
            .load_session(sid)
            .await
            .unwrap()
            .iter_events()
            .filter_map(|e| match &e.payload {
                agistack_core::agent::session::SessionEventPayload::UserMessage {
                    message_id,
                    ..
                } => Some(message_id.clone()),
                _ => None,
            })
            .collect();
        if inputs.len() >= 2 {
            break;
        }
    }
    assert_eq!(inputs.len(), 2, "{inputs:?}");
    assert_eq!(
        inputs
            .iter()
            .filter(|id| id.starts_with("schedule:shared-"))
            .count(),
        1
    );
    second.kernel.dispose().await;
    third.kernel.dispose().await;
    pg.pool().close().await;
}

#[derive(Default)]
struct ScheduleModel(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl SurfaceModelPort for ScheduleModel {
    async fn generate_step(
        &self,
        h: &agistack_core::EpochHeader,
        m: &[agistack_core::DerivedModelMessage],
    ) -> agistack_core::ports::CoreResult<agistack_core::ModelStepOutput> {
        let mut out = LocalEchoModel.generate_step(h, m).await?;
        if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
            out.content.clear();
            out.stream.clear();
            out.stop_reason = Some(agistack_core::StopReason::ToolUse);
            out.tool_calls = vec![agistack_core::ToolCallSpec {
                call_id: "timer".into(),
                name: "schedule_create".into(),
                raw_arguments:
                    json!({"title":"once","kind":"after","after_seconds":2,"prompt":"go"})
                        .to_string(),
            }];
        }
        Ok(out)
    }
}

#[tokio::test]
#[ignore = "requires disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_schedule_created_by_agent_survives_handoff() {
    let url = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").unwrap();
    let pg = PgStore::connect(&url, 8).await.unwrap();
    pg.migrate().await.unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let project = format!("test-{}", uuid::Uuid::new_v4().simple());
    let p = make_principal(&project, "member");
    let first = Instance::with_model(
        &pg,
        &project,
        workspace.path(),
        Arc::new(ScheduleModel::default()),
    )
    .await;
    let (status, reply) = first
        .post(
            AGENT_RUNTIME_PLUGIN_ID,
            "/sessions/demo/messages",
            p.clone(),
            json!({"operation_id":"timer123","message":"go"}),
        )
        .await;
    assert_eq!(status, 200, "{reply}");
    first.kernel.dispose().await;
    drop(first);
    let second = Instance::new(&pg, &project, workspace.path()).await;
    let (status, list) = call_route(
        &second.kernel,
        ORCH,
        "GET",
        "/schedules",
        BTreeMap::from([("scope".into(), "demo".into())]),
        p.clone(),
        None,
    )
    .await;
    assert_eq!(status, 200, "{list}");
    assert!(list.to_string().contains("shared-"), "{list} {reply}");
    let id = list[0]["id"].as_str().unwrap();
    let due = list[0]["next_fire_at_ms"].as_i64().unwrap();
    let journal = agistack_runtime::journal::ScopedJournal::owned(ORCH, Arc::new(pg.journal()));
    let third = Instance::new(&pg, &project, workspace.path()).await;
    for _ in 0..80 {
        let (_, state) = current_state(&journal, &p).await;
        if state["entries"][id]["schedule"]["active"] == false
            && state["entries"][id]["pending"].is_null()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    inject_lost_ack(&journal, &p, id, due).await;
    for _ in 0..80 {
        let (_, state) = current_state(&journal, &p).await;
        if state["entries"][id]["pending"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (_, state) = current_state(&journal, &p).await;
    assert!(state["entries"][id]["pending"].is_null(), "{state}");
    assert_eq!(state["entries"]["shared-orphan"]["pending"], due);
    let (status, notices) = call_route(
        &second.kernel,
        ORCH,
        "GET",
        "/schedules",
        BTreeMap::from([("unconfirmed".into(), "1".into())]),
        p.clone(),
        None,
    )
    .await;
    assert_eq!(status, 200, "{notices}");
    assert_eq!(
        notices,
        json!([{"schedule_id":"shared-orphan","session_id":"demo","due_ms":due}])
    );
    let events = second.runtime.load_session("demo").await.unwrap();
    let ids: Vec<_> = events
        .iter_events()
        .filter_map(|e| match &e.payload {
            agistack_core::agent::session::SessionEventPayload::UserMessage {
                message_id, ..
            } if message_id.starts_with("schedule:") => Some(message_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec![format!("schedule:{id}:{due}")]);
    third.kernel.dispose().await;
    second.kernel.dispose().await;
    pg.pool().close().await;
}

async fn current_state(
    j: &agistack_runtime::journal::ScopedJournal,
    p: &PrincipalContext,
) -> (i64, Value) {
    let (rev, body) = j.load(&p.tenant_id, &p.user_id).await.unwrap().unwrap();
    (rev, serde_json::from_str(&body).unwrap())
}

// Simulate the scheduler crashing after the Agent's terminal append, before
// its own CAS. An unrelated pending occurrence has no such proof.
async fn inject_lost_ack(
    j: &agistack_runtime::journal::ScopedJournal,
    p: &PrincipalContext,
    id: &str,
    due: i64,
) {
    let (rev, mut state) = current_state(j, p).await;
    let row = &mut state["entries"][id];
    row["pending"] = json!(due);
    row["probe_at"] = json!(0);
    let mut orphan = row.clone();
    orphan["schedule"]["id"] = json!("shared-orphan");
    state["entries"]["shared-orphan"] = orphan;
    let batch = agistack_runtime::journal::JournalBatch {
        expected_revision: rev,
        body: state.to_string(),
        due: Some(0),
        ..Default::default()
    };
    assert!(j
        .compare_and_append(&p.tenant_id, &p.user_id, batch)
        .await
        .unwrap());
}

#[tokio::test]
#[ignore = "requires disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_legacy_schedule_requires_the_original_operation() {
    let url = std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").unwrap();
    let pg = PgStore::connect(&url, 8).await.unwrap();
    pg.migrate().await.unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let db = SqliteStore::open(&workspace.path().join("old.db")).unwrap();
    let project = format!("test-{}", uuid::Uuid::new_v4().simple());
    let p = make_principal(&project, "member");
    let first = Instance::boot(
        &pg,
        &project,
        workspace.path(),
        Arc::new(ScheduleModel::default()),
        Some(&db),
        true,
    )
    .await;
    let (status, reply) = first
        .post(
            AGENT_RUNTIME_PLUGIN_ID,
            "/sessions/old/messages",
            p.clone(),
            json!({"operation_id":"legacy123","message":"go"}),
        )
        .await;
    assert_eq!(status, 200, "{reply}");
    let mut rows = db.schedules().list_all().unwrap();
    assert_eq!(rows.len(), 1, "{reply}");
    let original = rows.pop().unwrap();
    // A copied row with no corresponding ToolResult cannot be promoted.
    let mut copy = original.clone();
    copy.id = format!("sched-{}", uuid::Uuid::new_v4());
    db.schedules().upsert(&copy).unwrap();
    first.kernel.dispose().await;
    drop(first);
    let second = Instance::boot(
        &pg,
        &project,
        workspace.path(),
        Arc::new(LocalEchoModel),
        Some(&db),
        false,
    )
    .await;
    let admin = make_principal(&project, "superadmin");
    let journal = agistack_runtime::journal::ScopedJournal::owned(ORCH, Arc::new(pg.journal()));
    let (status, _) = call_route(
        &second.kernel,
        ORCH,
        "GET",
        "/schedules",
        BTreeMap::new(),
        admin.clone(),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert!(journal
        .load(&project, &admin.user_id)
        .await
        .unwrap()
        .is_none());
    use agistack_runtime::ScopedStoragePort;
    let kv = crate::adapters::SqliteScopedStorageAdapter::new(db.state());
    kv.set_value(&project,ORCH,"schedules:v1",json!([{"id":"previous","scope_id":"old","owner_tenant_id":project,"created_at_ms":1,"enabled":true,"prompt":"old job","name":"old job","spec":{"kind":"after","after_seconds":3600}}])).await.unwrap();
    let confirm = json!({"id":"previous","session_id":"old","created_at_ms":1,"activate":true});
    let (status, claim) = second
        .post(ORCH, "/legacy", admin.clone(), confirm.clone())
        .await;
    assert_eq!(status, 200, "{claim}");
    assert!(claim["id"].as_str().unwrap().starts_with("shared-"));
    let (_, again) = second.post(ORCH, "/legacy", admin.clone(), confirm).await;
    assert_eq!(claim, again);
    let (status, reply) = call_route(
        &second.kernel,
        ORCH,
        "GET",
        "/schedules",
        BTreeMap::from([("scope".into(), "old".into())]),
        p.clone(),
        None,
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    second.kernel.dispose().await;
    drop(second);
    let third = Instance::new(&pg, &project, workspace.path()).await;
    let (_, list) = call_route(
        &third.kernel,
        ORCH,
        "GET",
        "/schedules",
        BTreeMap::new(),
        p.clone(),
        None,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{reply} {list}");
    assert_eq!(list[0]["id"], format!("shared-{}", original.id));
    assert_eq!(
        list[0]["next_fire_at_ms"],
        original.next_fire_at_ms.unwrap()
    );
    third.kernel.dispose().await;
    pg.pool().close().await;
}
