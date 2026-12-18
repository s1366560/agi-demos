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
        let p = make_principal(tenant, "member");
        (p.user_id == user).then_some(p)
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
        let dir = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("cloud");
        kernel.attach_journal_port(Arc::new(pg.journal()));
        kernel.attach_identity_port(Arc::new(Identity));
        let runtime = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(pg.multi_tenant_sessions(project)),
            Arc::new(LocalEchoModel),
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
        pm.register_native_plugin(Arc::new(OrchestrationFactory::new(None, None)));
        pm.bootstrap_all(&[
            LLM_PLUGIN_ID.into(),
            AGENT_RUNTIME_PLUGIN_ID.into(),
            WF.into(),
            ORCH.into(),
        ])
        .await;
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
