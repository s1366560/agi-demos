//! An approved gate and its original Agent input survive a process change.
use super::*;

const PATH: &str = "/workflows/supervised/run";

// Simulate successful output from the same verifiable endpoint. LocalEchoModel
// itself has no remote identity and must not authorize a supervised successor.
struct Recovered;
#[async_trait::async_trait]
impl SurfaceModelPort for Recovered {
    fn supervision_binding(&self) -> Option<String> {
        Stalled.supervision_binding()
    }
    async fn generate_step(
        &self,
        header: &agistack_core::EpochHeader,
        history: &[agistack_core::DerivedModelMessage],
    ) -> agistack_core::ports::CoreResult<agistack_core::ModelStepOutput> {
        LocalEchoModel.generate_step(header, history).await
    }
}

async fn register(first: &Instance, p: &PrincipalContext) {
    let (status, result) = first
        .post(
            WF,
            "/workflows",
            make_principal(&p.tenant_id, "superadmin"),
            json!({
                "id":"supervised","name":"Supervised","steps":[
                    {"kind":"approval_gate","id":"approval","prompt":"Begin?"},
                    {"kind":"agent_prompt","id":"effect","prompt":"go"},
                    {"kind":"approval_gate","id":"later","prompt":"Next?"}
                ]
            }),
        )
        .await;
    assert_eq!(status, 200, "{result}");
}

async fn paused(first: &Instance, p: &PrincipalContext) -> Value {
    register(first, p).await;
    first
        .runtime
        .rebind_model("test", "test", Arc::new(Stalled), true);
    let (status, run) = first.post(WF, PATH, p.clone(), json!({})).await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["status"], "awaiting_approval");
    let gate: Value = serde_json::from_str(run["steps"][0]["output"].as_str().unwrap()).unwrap();
    let (status,r)=first.post(WF,PATH,p.clone(),json!({
        "session_id":run["session_id"],
        "decision":{"run_id":run["run_id"],"approval_call_id":gate["approval_call_id"],"approve":true}
    })).await;
    assert_eq!(status, 200, "{r}");
    assert_eq!(r["status"], "resumable", "{r}");
    assert_eq!(r["steps"].as_array().unwrap().len(), 2);
    assert_eq!(r["steps"][0]["status"], "completed");
    let step: Value = serde_json::from_str(r["steps"][1]["output"].as_str().unwrap()).unwrap();
    assert_eq!(step["code"], "LOOP_PAUSED", "{step}");
    assert_eq!(step["status"], "awaiting_user");
    json!({
        "session_id":r["session_id"],"resume_run_id":r["run_id"],
        "intervention":{"operation_id":step["operation_id"],"supervision":{
          "session_id":r["session_id"],"request_id":uuid::Uuid::new_v4().to_string(),
          "action":"guide","guidance":"finish without tools","expected_revision":step["revision"],
        }}
    })
}

async fn continue_once(node: &Instance, p: &PrincipalContext, req: &Value) {
    node.runtime
        .rebind_model("test", "test", Arc::new(Recovered), true);
    let mut stale = req.clone();
    stale["intervention"]["operation_id"] = json!("wfstep-other");
    let (status, _) = node.post(WF, PATH, p.clone(), stale).await;
    assert_eq!(status, 409);
    let (status, mut r) = node.post(WF, PATH, p.clone(), req.clone()).await;
    assert_eq!(status, 200, "{r}");
    for _ in 0..30 {
        if r["status"] == "awaiting_approval" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (status, record) = node
            .post(
                WF,
                PATH,
                p.clone(),
                json!({"session_id":req["session_id"],"resume_run_id":req["resume_run_id"]}),
            )
            .await;
        assert_eq!(status, 200, "{record}");
        r = record;
    }
    assert_eq!(r["status"], "awaiting_approval", "{r}");
    assert_eq!(r["steps"][0]["status"], "completed");
    assert_eq!(r["steps"][1]["status"], "completed");
    assert_eq!(r["steps"][2]["step_id"], "later");
    assert_eq!(r["run_id"], req["resume_run_id"]);
    assert_eq!(node.post(WF, PATH, p.clone(), req.clone()).await.0, 409);
    let log = node
        .runtime
        .load_session(req["session_id"].as_str().unwrap())
        .await
        .unwrap();
    let inputs=log.iter_events().filter(|e|matches!(&e.payload,
        agistack_core::agent::session::SessionEventPayload::UserMessage{message_id,..} if message_id.starts_with("op-wfstep-"))).count();
    assert_eq!(inputs, 1);
}

#[tokio::test]
async fn sqlite_workflow_reconnects_only_the_paused_step_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let p = make_principal("team", "member");
    let first = sqlite_instance(dir.path()).await;
    let request = paused(&first, &p).await;
    first.kernel.dispose().await;
    drop(first);
    let next = sqlite_instance(dir.path()).await;
    continue_once(&next, &p, &request).await;
    next.kernel.dispose().await;
}

#[tokio::test]
#[ignore = "requires disposable AGISTACK_AGENT_TEST_DATABASE_URL"]
async fn postgres_workflow_reconnects_only_the_paused_step_after_restart() {
    let pg = PgStore::connect(
        &std::env::var("AGISTACK_AGENT_TEST_DATABASE_URL").unwrap(),
        8,
    )
    .await
    .unwrap();
    pg.migrate().await.unwrap();
    let project = format!("test-{}", uuid::Uuid::new_v4().simple());
    let dir = tempfile::tempdir().unwrap();
    let p = make_principal(&project, "member");
    let first = Instance::new(&pg, &project, dir.path()).await;
    let request = paused(&first, &p).await;
    let other = Instance::new(&pg, &project, dir.path()).await;
    // These standalone hosts normally discover the same workspace definition.
    register(&other, &p).await;
    first.kernel.dispose().await;
    drop(first);
    continue_once(&other, &p, &request).await;
    other.kernel.dispose().await;
    pg.pool().close().await;
}
