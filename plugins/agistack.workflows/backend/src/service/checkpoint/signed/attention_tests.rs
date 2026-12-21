use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct FailedAgent(AtomicUsize);

#[async_trait]
impl WorkflowExecutorPort for FailedAgent {
    fn tracks_operations(&self) -> bool {
        true
    }

    async fn agent_operation(&self, command: Value) -> CoreResult<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let actions = if command["message"] == "retry" {
            vec!["resume"]
        } else {
            Vec::new()
        };
        Ok(json!({
            "session_id": command["session_id"], "operation_id": command["operation_id"],
            "status": "failed", "revision": 7, "failure": {"actions": actions}
        }))
    }

    async fn run_agent_prompt(&self, _: &str, _: &str, _: Option<&str>) -> CoreResult<String> {
        unreachable!()
    }
    async fn run_ptc_script(&self, _: &str, _: &str, _: &str, _: &[String]) -> CoreResult<String> {
        unreachable!()
    }
    fn request_gate_approval(&self, _: &str, _: &str, _: &str) -> String {
        unreachable!()
    }
}

fn register(service: &WorkflowService, prompt: &str) {
    service.register(
        serde_json::from_value(json!({
            "id": "flow", "name": "Test", "steps": [
                {"kind": "agent_prompt", "id": "one", "prompt": prompt}
            ]
        }))
        .unwrap(),
    );
}

#[tokio::test]
async fn attention_includes_only_inspectable_legacy_operations_without_redispatch() {
    let service = WorkflowService::new();
    let executor = FailedAgent::default();
    let owner = RunIdentity {
        caller: ("tenant", "owner"),
        instance: Some(("tenant", "project", 7)),
    };
    register(&service, "retry");
    let run = service
        .run_as("flow", "s", &[], owner, None, &executor)
        .await
        .unwrap();
    assert_eq!(run.status, RESUME);
    assert!(run.checkpoint.is_none());
    assert_eq!(service.inspect("s", &[], owner, &run.run_id).unwrap(), run);
    let issues = service.attention("s", &[], owner).await.unwrap();
    assert_eq!(
        serde_json::to_value(issues).unwrap(),
        json!([{
            "run_id": run.run_id, "status": RESUME
        }])
    );
    for (sid, roots, identity) in [
        ("other", vec![], owner),
        ("s", vec![PathBuf::from("different")], owner),
        (
            "s",
            vec![],
            RunIdentity {
                caller: ("tenant", "other"),
                ..owner
            },
        ),
        (
            "s",
            vec![],
            RunIdentity {
                caller: ("other", "owner"),
                ..owner
            },
        ),
        (
            "s",
            vec![],
            RunIdentity {
                instance: Some(("tenant", "project", 8)),
                ..owner
            },
        ),
        (
            "s",
            vec![],
            RunIdentity {
                instance: Some(("tenant", "other", 7)),
                ..owner
            },
        ),
    ] {
        assert!(service.inspect(sid, &roots, identity, &run.run_id).is_err());
        assert!(service
            .attention(sid, &roots, identity)
            .await
            .unwrap()
            .is_empty());
    }
    register(&service, "different");
    assert!(service.inspect("s", &[], owner, &run.run_id).is_err());
    assert!(service.attention("s", &[], owner).await.unwrap().is_empty());
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_session_match_alone_cannot_disclose_an_unbound_legacy_failure() {
    let service = WorkflowService::new();
    register(&service, "stop");
    let owner = ("tenant", "owner").into();
    let run = service
        .run_as("flow", "s", &[], owner, None, &FailedAgent::default())
        .await
        .unwrap();
    assert_eq!(run.status, "failed");
    assert!(service.inspect("s", &[], owner, &run.run_id).is_err());
    assert!(service.attention("s", &[], owner).await.unwrap().is_empty());
}
