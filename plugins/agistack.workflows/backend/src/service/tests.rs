use super::*;
use agistack_workflows_contracts::WorkflowDecision;
use std::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>, bool);

#[async_trait]
impl WorkflowExecutorPort for Recorder {
    async fn policy(
        &self,
        artifact: &str,
        operation: &str,
        input: serde_json::Value,
    ) -> CoreResult<serde_json::Value> {
        if self.1 && operation == "workflow.advance" {
            return Err(CoreError::Storage("policy unavailable".into()));
        }
        let prefix = match artifact {
            "v1" => "",
            "v2" => "v2: ",
            _ => return Err(CoreError::Storage("unknown policy".into())),
        };
        crate::policy::evaluate(operation, input, prefix).map_err(|e| CoreError::Plan(e.into()))
    }

    async fn run_agent_prompt(&self, _: &str, prompt: &str, _: Option<&str>) -> CoreResult<String> {
        self.0.lock().unwrap().push(prompt.into());
        if prompt == "after" {
            tokio::task::yield_now().await;
        }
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
    assert_eq!(run(("t", "a"), Some(&approval)).await.unwrap(), finished);
    let mut opposite = approval.clone();
    opposite.approve = false;
    assert!(run(("t", "a"), Some(&opposite)).await.is_err());
    assert!(run(("t", "b"), Some(&approval)).await.is_err());
    assert!(run(("other", "a"), Some(&approval)).await.is_err());
    assert!(svc
        .run_as(
            "approval",
            "s",
            &["different".into()],
            ("t", "a"),
            Some(&approval),
            &exec
        )
        .await
        .is_err());
    register(&svc, "changed");
    assert!(run(("t", "a"), Some(&approval)).await.is_err());
    assert_eq!(*exec.0.lock().unwrap(), ["once", "after"]);
}

#[tokio::test]
async fn in_flight_reentry_cannot_execute_the_continuation_twice() {
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder::default();
    let run = |decision| svc.run_as("approval", "s", &[], ("t", "a"), decision, &exec);
    let approval = WorkflowDecision {
        run_id: run(None).await.unwrap().run_id,
        approval_call_id: "call-gate".into(),
        approve: true,
    };
    let mut first = Box::pin(run(Some(&approval)));
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert!(run(Some(&approval)).await.is_err());
    assert_eq!(*exec.0.lock().unwrap(), ["once", "after"]);
    let result = first.await.unwrap();
    assert_eq!(run(Some(&approval)).await.unwrap(), result);
    assert_eq!(*exec.0.lock().unwrap(), ["once", "after"]);
}

#[tokio::test]
async fn missing_ownership_and_wrong_gate_cannot_resume_or_claim_a_receipt() {
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder::default();
    let run = |owner, decision| svc.run_as("approval", "s", &[], owner, decision, &exec);
    let owner = ("t", "a");
    let missing = WorkflowDecision {
        run_id: svc.run("approval", "s", &exec).await.unwrap().run_id,
        approval_call_id: "call-gate".into(),
        approve: true,
    };
    assert!(run(owner, Some(&missing)).await.is_err());
    let valid = WorkflowDecision {
        run_id: run(owner, None).await.unwrap().run_id,
        ..missing.clone()
    };
    let forged = WorkflowDecision {
        approval_call_id: "unknown".into(),
        ..valid.clone()
    };
    assert!(run(owner, Some(&forged)).await.is_err());
    assert!(run(("", "a"), Some(&valid)).await.is_err());
    assert!(run(("t", " "), Some(&valid)).await.is_err());
    assert_eq!(run(owner, Some(&valid)).await.unwrap().status, "completed");
    assert!(run(owner, Some(&forged)).await.is_err());
    assert_eq!(*exec.0.lock().unwrap(), ["once", "once", "after"]);
}

#[tokio::test]
async fn corrupt_resume_offset_cannot_skip_work_between_identical_gates() {
    let svc = WorkflowService::new();
    let exec = Recorder::default();
    let gate = json!({"kind":"approval_gate","id":"check","prompt":"Continue?"});
    svc.register(
        serde_json::from_value(json!({
            "id":"repeat", "name":"Repeat", "steps":[
                gate, {"kind":"agent_prompt","id":"work","prompt":"between"}, gate
            ]
        }))
        .unwrap(),
    );
    let run = |decision| svc.run_as("repeat", "s", &[], ("t", "a"), decision, &exec);
    let waiting = run(None).await.unwrap();
    {
        let mut state = svc.inner.write().unwrap();
        let checkpoint = state.checkpoints.get_mut(&waiting.run_id).unwrap();
        let mut data: serde_json::Value =
            serde_json::from_str(&checkpoint.steps[0].output).unwrap();
        data["next"] = json!(3);
        checkpoint.steps[0].output = data.to_string();
    }
    let decision = WorkflowDecision {
        run_id: waiting.run_id.clone(),
        approval_call_id: "call-check".into(),
        approve: true,
    };
    assert!(run(Some(&decision)).await.is_err());
    assert_eq!(svc.list_runs(1), vec![waiting]);
    assert!(exec.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn approvals_outlive_display_history_and_replay_their_own_checkpoint() {
    let svc = WorkflowService::new();
    let exec = Recorder::default();
    svc.register(
        serde_json::from_value(json!({
            "id":"two", "name":"Two", "steps":[
                {"kind":"approval_gate","id":"one","prompt":"First?"},
                {"kind":"approval_gate","id":"two","prompt":"Second?"}
            ]
        }))
        .unwrap(),
    );
    let run = |sid, decision| svc.run_as("two", sid, &[], ("t", "a"), decision, &exec);
    let first = WorkflowDecision {
        run_id: run("s", None).await.unwrap().run_id,
        approval_call_id: "call-one".into(),
        approve: true,
    };
    for _ in 0..100 {
        run("other", None).await.unwrap();
    }
    assert!(run("other", Some(&first)).await.is_err());
    let waiting = run("s", Some(&first)).await.unwrap();
    assert_eq!(waiting.status, "awaiting_approval");
    let mut second = first.clone();
    second.approval_call_id = "call-two".into();
    second.approve = false;
    let rejected = run("s", Some(&second)).await.unwrap();
    assert_eq!(rejected.status, "rejected");
    assert_eq!(run("s", Some(&first)).await.unwrap(), waiting);
    // Replaying the first decision must never roll the run back to gate two.
    assert_eq!(
        svc.inner.read().unwrap().checkpoints.get(&first.run_id),
        Some(&rejected)
    );
    assert_eq!(run("s", Some(&second)).await.unwrap(), rejected);
    assert!(run("other", Some(&first)).await.is_err());
    let second = WorkflowDecision {
        approve: true,
        ..second.clone()
    };
    assert!(run("s", Some(&second)).await.is_err());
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
    // The pending marker must stay attached to its original branch. A swapped
    // pair of rows would otherwise resend the completed write instead of retrying B.
    let mut swapped = first.clone();
    swapped.steps.swap(0, 1);
    let restore = |run| {
        svc.inner
            .write()
            .unwrap()
            .checkpoints
            .insert(first.run_id.clone(), run);
    };
    restore(swapped);
    assert!(resume("a").await.is_err());
    restore(first.clone());
    let (a, b) = tokio::join!(resume("a"), resume("a"));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let last = a.or(b).unwrap();
    assert_eq!(last.status, "completed");
    assert_eq!(last.run_id, first.run_id);
    assert_eq!(*exec.0.lock().unwrap(), ["write", "retry", "retry"]);
}

#[tokio::test]
async fn session_instance_fences_pending_approvals_and_receipt_replay() {
    let svc = WorkflowService::new();
    let exec = Recorder::default();
    register(&svc, "once");
    let run = |instance, decision| {
        svc.run_as(
            "approval",
            "same-id",
            &[],
            checkpoint::RunIdentity {
                caller: ("platform", "admin"),
                instance,
            },
            decision,
            &exec,
        )
    };
    for invalid in [("", "project", 1), ("org", "", 1), ("org", "project", 0)] {
        assert!(run(Some(invalid), None).await.is_err());
    }
    let original = Some(("org", "project", 1));
    let approval = WorkflowDecision {
        run_id: run(original, None).await.unwrap().run_id,
        approval_call_id: "call-gate".into(),
        approve: true,
    };
    let changed = [
        Some(("org", "project", 2)),
        Some(("org", "different", 1)),
        Some(("other", "project", 1)),
        None,
    ];
    for instance in changed {
        assert!(run(instance, Some(&approval)).await.is_err());
    }
    assert_eq!(*exec.0.lock().unwrap(), ["once"]);
    let completed = run(original, Some(&approval)).await.unwrap();
    assert_eq!(completed.status, "completed");
    assert_eq!(run(original, Some(&approval)).await.unwrap(), completed);
    for instance in changed {
        assert!(run(instance, Some(&approval)).await.is_err());
    }
    assert_eq!(*exec.0.lock().unwrap(), ["once", "after"]);

    // Build a checkpoint with the exact pre-migration SQLite binding.
    // It remains valid locally, but cannot prove a PG session generation.
    use sha2::{Digest, Sha256};
    let def = svc.get("approval").unwrap();
    let old_scope =
        serde_json::to_vec(&(("platform", "admin"), "same-id", json!([]), &def)).unwrap();
    let old_binding = format!("{:x}", Sha256::digest(old_scope));
    let waiting = svc
        .run_definition(&def, "same-id", &exec, &old_binding, None)
        .await
        .unwrap();
    let legacy = WorkflowDecision {
        run_id: waiting.run_id,
        ..approval.clone()
    };
    assert!(run(original, Some(&legacy)).await.is_err());
    assert_eq!(run(None, Some(&legacy)).await.unwrap().status, "completed");
}

#[tokio::test]
async fn signed_run_keeps_its_own_inputs_definition_and_program_during_upgrade() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    let svc = WorkflowService::new();
    let exec = Recorder::default();
    let define = |last| {
        svc.register(
            serde_json::from_value(json!({
                "id":"same","name":"Run","steps":[
                    {"kind":"agent","id":"start","prompt":"start {{input.code}}"},
                    {"kind":"approval_gate","id":"g","prompt":"Approve {{input.code}}?"},
                    {"kind":"agent","id":"end","prompt":last}
                ]
            }))
            .unwrap(),
        )
    };
    define("first {{input.code}}");
    let run = |artifact, req: &RunWorkflowRequest| {
        svc.run_signed(
            ("same", "s"),
            &[],
            ("t", "a").into(),
            req.clone(),
            artifact,
            &exec,
        )
    };
    let input = |code| {
        serde_json::from_value::<RunWorkflowRequest>(json!({"input":{"code":code}})).unwrap()
    };
    let first = run("v1", &input("A")).await.unwrap();
    assert!(first.steps[1].output.contains("Approve A?"));
    assert!(svc.policy_in_use("v1").unwrap());
    define("second {{input.code}}");
    let second = run("v2", &input("B")).await.unwrap();
    assert!(svc
        .inspect("s", &[], ("t", "b").into(), &first.run_id)
        .is_err());
    assert_eq!(
        svc.inspect("s", &[], ("t", "a").into(), &first.run_id)
            .unwrap(),
        first
    );
    let resume = |r: &WorkflowRunResult| RunWorkflowRequest {
        decision: Some(WorkflowDecision {
            run_id: r.run_id.clone(),
            approval_call_id: "call-g".into(),
            approve: true,
        }),
        ..Default::default()
    };
    let mut altered = resume(&first);
    altered.input = input("B").input;
    assert!(run("v2", &altered).await.is_err());
    let req = resume(&first);
    let done = run("v2", &req).await.unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(run("v2", &req).await.unwrap(), done);
    assert!(!svc.policy_in_use("v1").unwrap());
    assert!(svc.policy_in_use("v2").unwrap());
    assert_eq!(
        run("v2", &resume(&second)).await.unwrap().status,
        "completed"
    );
    assert_eq!(
        &*exec.0.lock().unwrap(),
        &["start A", "v2: start B", "first A", "v2: second B"]
    );
}

#[tokio::test]
async fn policy_failure_after_effect_never_discards_the_completed_prefix() {
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder(Mutex::default(), true);
    let result = svc
        .run_signed(
            ("approval", "s"),
            &[],
            ("t", "a").into(),
            Default::default(),
            "v1",
            &exec,
        )
        .await
        .unwrap();
    assert_eq!(result.status, "failed");
    assert_eq!(result.steps[0].output, "once");
    assert!(!result.steps.iter().any(|s| s.status == "awaiting_approval"));
    assert_eq!(
        svc.inspect("s", &[], ("t", "a").into(), &result.run_id)
            .unwrap(),
        result
    );
    let issues = svc.attention("s", &[], ("t", "a").into()).await.unwrap();
    assert_eq!(
        serde_json::to_value(issues).unwrap(),
        json!([{"run_id":result.run_id,"status":"failed"}])
    );
    for (session, caller) in [
        ("s", ("t", "other")),
        ("other", ("t", "a")),
        ("s", ("other", "a")),
    ] {
        assert!(svc
            .attention(session, &[], caller.into())
            .await
            .unwrap()
            .is_empty());
    }
    assert_eq!(&*exec.0.lock().unwrap(), &["once"]);
    assert!(!svc.policy_in_use("v1").unwrap());
}

#[tokio::test]
async fn signed_run_rejects_tampering_and_concurrent_decisions_before_replaying() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder::default();
    let run = |request| {
        svc.run_signed(
            ("approval", "s"),
            &[],
            ("t", "a").into(),
            request,
            "v1",
            &exec,
        )
    };
    let waiting = run(Default::default()).await.unwrap();
    assert!(serde_json::to_value(&waiting)
        .unwrap()
        .get("checkpoint")
        .is_none());
    let encoded = waiting.encode_steps().unwrap();
    let (steps, cp) = WorkflowRunResult::decode_steps(&encoded).unwrap();
    assert_eq!(steps, waiting.steps);
    assert_eq!(cp, waiting.checkpoint);
    let req = RunWorkflowRequest {
        decision: Some(WorkflowDecision {
            run_id: waiting.run_id.clone(),
            approval_call_id: "call-gate".into(),
            approve: true,
        }),
        ..Default::default()
    };
    let replace = |value| {
        svc.inner
            .write()
            .unwrap()
            .checkpoints
            .insert(waiting.run_id.clone(), value);
    };
    for change in [0, 1, 2, 3] {
        let mut forged = waiting.clone();
        let cp = forged.checkpoint.as_mut().unwrap();
        match change {
            0 => cp.definition.steps.clear(),
            1 => cp.artifact = "v2".into(),
            2 => {
                cp.input.insert("injected".into(), json!("new"));
            }
            _ => forged.steps[0].output = "changed".into(),
        }
        replace(forged);
        assert!(svc
            .inspect("s", &[], ("t", "a").into(), &waiting.run_id)
            .is_err());
        assert!(run(req.clone()).await.is_err());
    }
    replace(waiting.clone());
    let (a, b) = tokio::join!(run(req.clone()), run(req.clone()));
    let terminal = run(req).await.unwrap();
    assert_eq!(terminal.status, "completed");
    assert!(a.ok() == Some(terminal.clone()) || b.ok() == Some(terminal));
    assert_eq!(&*exec.0.lock().unwrap(), &["once", "after"]);
}

#[tokio::test]
async fn cancelling_a_signed_continuation_preserves_the_decision_without_replaying() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    let svc = WorkflowService::new();
    register(&svc, "once");
    let exec = Recorder::default();
    let run = |request| {
        svc.run_signed(
            ("approval", "s"),
            &[],
            ("t", "a").into(),
            request,
            "v1",
            &exec,
        )
    };
    let waiting = run(Default::default()).await.unwrap();
    let req = RunWorkflowRequest {
        decision: Some(WorkflowDecision {
            run_id: waiting.run_id.clone(),
            approval_call_id: "call-gate".into(),
            approve: true,
        }),
        ..Default::default()
    };
    {
        let mut running = Box::pin(run(req.clone()));
        assert!(futures::poll!(running.as_mut()).is_pending());
        assert!(svc.policy_in_use("v1").unwrap());
    }
    let interrupted = svc
        .inspect("s", &[], ("t", "a").into(), &waiting.run_id)
        .unwrap();
    assert_eq!(interrupted.status, "interrupted");
    assert_eq!(interrupted.steps[0], waiting.steps[0]);
    assert_eq!(run(req).await.unwrap(), interrupted);
    assert!(!svc.policy_in_use("v1").unwrap());
    assert_eq!(&*exec.0.lock().unwrap(), &["once", "after"]);
}

#[tokio::test]
async fn signed_recovery_reuses_original_artifact_and_does_not_repeat_parallel_sibling() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    let svc = WorkflowService::new();
    svc.register(
        serde_json::from_value(json!({
            "id":"parallel","name":"Parallel","steps":[
                {"kind":"parallel","id":"both","branches":[
                    {"kind":"agent_prompt","id":"a","prompt":"write"},
                    {"kind":"agent_prompt","id":"b","prompt":"retry"}
                ]},
                {"kind":"agent_prompt","id":"c","prompt":"after"}
            ]
        }))
        .unwrap(),
    );
    let exec = Recorder::default();
    let run = |version, req| {
        svc.run_signed(
            ("parallel", "s"),
            &[],
            ("t", "a").into(),
            req,
            version,
            &exec,
        )
    };
    let first = run("v1", RunWorkflowRequest::default()).await.unwrap();
    assert_eq!(first.status, "resumable");
    assert!(svc.policy_in_use("v1").unwrap());
    let req = RunWorkflowRequest {
        resume_run_id: Some(first.run_id.clone()),
        ..Default::default()
    };
    let mut changed = req.clone();
    changed.input = Some(Default::default());
    assert!(run("v2", changed).await.is_err());
    let (a, b) = tokio::join!(run("v2", req.clone()), run("v2", req));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let end = a.or(b).unwrap();
    assert_eq!(end.status, "completed");
    assert_eq!(end.run_id, first.run_id);
    assert!(!svc.policy_in_use("v1").unwrap());
    assert_eq!(
        *exec.0.lock().unwrap(),
        ["write", "retry", "retry", "after"]
    );
}

#[tokio::test]
async fn signed_agent_recovery_queries_the_reserved_operation_without_replaying_parallel_effects() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    struct LostReply {
        service: WorkflowService,
        sends: Mutex<Vec<String>>,
        missing_text: Mutex<bool>,
    }
    #[async_trait]
    impl WorkflowExecutorPort for LostReply {
        fn tracks_operations(&self) -> bool {
            true
        }
        async fn policy(
            &self,
            _: &str,
            op: &str,
            v: serde_json::Value,
        ) -> CoreResult<serde_json::Value> {
            crate::policy::process(op, v).map_err(|e| CoreError::Plan(e.into()))
        }
        async fn agent_operation(&self, cmd: serde_json::Value) -> CoreResult<serde_json::Value> {
            let op = cmd["operation_id"].as_str().unwrap().to_owned();
            let current = self.service.inner.read().unwrap().runs[0].clone();
            assert_eq!(current.status, "running");
            assert!(current.steps.iter().any(|s| s.output.contains(&op)));
            if cmd["query_only"] == false {
                self.sends.lock().unwrap().push(op.clone());
                if cmd["message"] == "lost" {
                    return Err(CoreError::Storage("acknowledgement lost".into()));
                }
            } else {
                assert!(cmd["message"].is_null());
                assert!(self.sends.lock().unwrap().contains(&op));
                if std::mem::take(&mut *self.missing_text.lock().unwrap()) {
                    return Ok(json!({"operation_id":op,"session_id":"s","status":"completed"}));
                }
            }
            Ok(json!({"operation_id":op,"session_id":"s","status":"completed","final_text":"done"}))
        }
        async fn run_agent_prompt(&self, _: &str, _: &str, _: Option<&str>) -> CoreResult<String> {
            panic!("untracked dispatch")
        }
        async fn run_ptc_script(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &[String],
        ) -> CoreResult<String> {
            unreachable!()
        }
        fn request_gate_approval(&self, _: &str, _: &str, _: &str) -> String {
            "original".into()
        }
    }
    let service = WorkflowService::new();
    service.register(
        serde_json::from_value(json!({"id":"flow","name":"Test","steps":[
            {"kind":"parallel","id":"p","branches":[
                {"kind":"agent_prompt","id":"one","prompt":"write"},
                {"kind":"agent_prompt","id":"two","prompt":"lost"},
                {"kind":"approval_gate","id":"gate","prompt":"Ready?"}
            ]},{"kind":"agent_prompt","id":"three","prompt":"later"}
        ]}))
        .unwrap(),
    );
    let exec = LostReply {
        service: service.clone(),
        sends: Mutex::new(vec![]),
        missing_text: Mutex::new(true),
    };
    let run = |request| {
        service.run_signed(
            ("flow", "s"),
            &[],
            ("tenant", "user").into(),
            request,
            "v1",
            &exec,
        )
    };
    let pending = run(RunWorkflowRequest::default()).await.unwrap();
    assert_eq!(pending.status, "resumable");
    assert_eq!(pending.steps[0].status, "completed");
    assert_eq!(pending.steps[1].status, "resumable");
    let incomplete = run(RunWorkflowRequest {
        resume_run_id: Some(pending.run_id.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(incomplete.status, "resumable");
    assert_eq!(incomplete.steps[1].status, "resumable");
    let data: serde_json::Value = serde_json::from_str(&incomplete.steps[1].output).unwrap();
    assert_eq!(data["status"], "unknown");
    assert_eq!(exec.sends.lock().unwrap().len(), 2);
    let later = run(RunWorkflowRequest {
        resume_run_id: Some(pending.run_id.clone()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(later.status, "awaiting_approval");
    assert_eq!(later.steps[2].output, pending.steps[2].output);
    assert_eq!(exec.sends.lock().unwrap().len(), 2);
    let done = run(RunWorkflowRequest {
        decision: Some(WorkflowDecision {
            run_id: pending.run_id,
            approval_call_id: "original".into(),
            approve: true,
        }),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(exec.sends.lock().unwrap().len(), 3);
}
