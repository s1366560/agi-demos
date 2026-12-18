use super::*;
use agistack_workflows_contracts::WorkflowDecision;
use std::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

#[async_trait]
impl WorkflowExecutorPort for Recorder {
    async fn run_agent_prompt(&self, _: &str, prompt: &str, _: Option<&str>) -> CoreResult<String> {
        self.0.lock().unwrap().push(prompt.into());
        match prompt {
            "retry"
                if self
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|x| *x == "retry")
                    .count()
                    == 1 =>
            {
                Err(CoreError::ToolRejected("no dispatch".into()))
            }
            "cancel" => Err(CoreError::Cancelled("stopped".into())),
            "fail" => Err(CoreError::Tool("failed".into())),
            _ => Ok(prompt.to_string()),
        }
    }
    async fn run_ptc_script(&self, _: &str, _: &str, _: &str, _: &[String]) -> CoreResult<String> {
        unreachable!()
    }
    fn request_gate_approval(&self, _: &str, gate_id: &str, _: &str) -> String {
        format!("call-{gate_id}")
    }
}

fn register(service: &WorkflowService, first: &str) {
    let def = serde_json::from_value(json!({
        "id":"approval", "name":"Approval", "steps":[
            {"kind":"parallel","id":"top","branches":[
                {"kind":"agent_prompt","id":"once","prompt":first},
                {"kind":"parallel","id":"inner","branches":[
                    {"kind":"approval_gate","id":"gate","prompt":"Continue?"}
                ]}
            ]},
            {"kind":"agent_prompt","id":"next","prompt":"after"}
        ]
    }))
    .unwrap();
    service.register(def);
}

#[tokio::test]
async fn nested_decisions_are_owner_bound_single_use_and_skip_finished_branches() {
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder::default();
    let run = |owner, decision| svc.run_as("approval", "s", &[], owner, decision, &exec);
    let waiting = run(("t", "a"), None).await.unwrap();
    assert_eq!(waiting.status, "awaiting_approval");
    let approval = WorkflowDecision {
        run_id: waiting.run_id,
        approval_call_id: "call-gate".into(),
        approve: true,
    };
    assert!(run(("t", "b"), Some(&approval)).await.is_err());
    register(&svc, "changed");
    assert!(run(("t", "a"), Some(&approval)).await.is_err());
    register(&svc, "once");
    let finished = run(("t", "a"), Some(&approval)).await.unwrap();
    assert_eq!(finished.status, "completed");
    assert!(finished.steps.iter().all(|s| s.status == "completed"));
    assert!(run(("t", "a"), Some(&approval)).await.is_err());
    assert_eq!(*exec.0.lock().unwrap(), ["once", "after"]);
}

#[tokio::test]
async fn failed_or_cancelled_parallel_branches_never_unlock_following_steps() {
    for (prompt, expected) in [("fail", "failed"), ("cancel", "cancelled")] {
        let svc = WorkflowService::new();
        register(&svc, prompt);
        let exec = Recorder::default();
        let run = svc.run("approval", "s", &exec).await.unwrap();
        assert_eq!(run.status, expected);
        assert_eq!(run.steps.last().unwrap().status, expected);
        assert_eq!(*exec.0.lock().unwrap(), [prompt]);
    }
}

#[tokio::test]
async fn retry_only_the_rejected_branch_and_preserve_its_completed_sibling() {
    let svc = WorkflowService::new();
    svc.register(
        serde_json::from_value(json!({
            "id":"two","name":"Two","steps":[
                {"kind":"parallel","id":"batch","branches":[
                    {"kind":"agent_prompt","id":"a","prompt":"write"},
                    {"kind":"agent_prompt","id":"b","prompt":"retry"}
                ]}
            ]
        }))
        .unwrap(),
    );
    let exec = Recorder::default();
    let first = svc
        .run_as("two", "s", &[], ("t", "a"), None, &exec)
        .await
        .unwrap();
    assert_eq!(first.status, "resumable");
    let resume = |user| svc.resume_as("two", "s", &[], ("t", user), &first.run_id, &exec);
    assert!(resume("b").await.is_err());
    let (a, b) = tokio::join!(resume("a"), resume("a"));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let last = a.or(b).unwrap();
    assert_eq!(last.status, "completed");
    assert_eq!(last.run_id, first.run_id);
    assert_eq!(*exec.0.lock().unwrap(), ["write", "retry", "retry"]);
}
