use super::*;
use agistack_contracts::recovery::EffectStatus;

struct NoDispatch;
#[async_trait]
impl Ports for NoDispatch {
    async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
        panic!("no policy command should synchronously invoke the provider");
    }
}

fn blocked(ask: bool) -> (Account, BotTask) {
    let call = json!({"tool":"write","workspace":".","binding":"original","call_id":"one",
        "arguments":{"path":"note","content":"hello"}});
    let (mut account, mut claim) = working(Phase::Tool(call));
    claim.config.workspace = ".".into();
    claim.config.tools = vec!["write".into()];
    claim.config.autonomous = Some(false);
    account
        .bots
        .insert(claim.config.id.clone(), claim.config.clone());
    let id = claim.task.task_id.clone();
    account.jobs.insert(id.clone(), claim.clone());
    let code = if ask {
        "APPROVAL_REQUIRED"
    } else {
        "SITE_RESTRICTED"
    };
    let reply = json!({"denied":true, "code":code,"execution":"not_started",
        "policy":if ask {"ask"} else {"deny"}, "policy_challenge":ask.then_some("challenge")});
    account.complete(&claim, &Ok((reply, vec![]))).unwrap();
    let saved = &account.jobs[&id];
    assert_eq!(
        saved.task.state,
        if ask {
            BotState::WaitingApproval
        } else {
            BotState::WaitingInput
        }
    );
    assert!(!saved.runnable());
    let failure = saved.task.failure.as_ref().unwrap();
    assert_eq!(failure.code, code);
    assert_eq!(failure.effect, EffectStatus::None);
    assert_eq!(saved.task.blocked_tool.as_deref(), Some("write"));
    if ask {
        let approval = saved.task.approval.as_ref().unwrap();
        assert_eq!(approval.tool.as_deref(), Some("write"));
        assert_eq!(approval.workspace.as_deref(), Some("."));
        assert_eq!(approval.target, saved.task.target);
        assert_eq!(
            serde_json::from_str::<Value>(approval.arguments.as_ref().unwrap()).unwrap(),
            json!({"path":"note","content":"hello"})
        );
    } else {
        assert!(saved.task.approval.is_none());
    }
    assert!(!serde_json::to_string(&saved.task)
        .unwrap()
        .contains("challenge"));
    let task = saved.task.clone();
    (account, task)
}

#[tokio::test]
async fn policy_block_parks_the_original_call_until_explicit_recheck_or_approval() {
    let dir = tempfile::tempdir().unwrap();
    for ask in [false, true] {
        let path = dir.path().join(id());
        let open = || Runtime::new(store::sqlite::open(&path).unwrap(), Arc::new(NoDispatch));
        let c = Caller {
            owner: Owner {
                user: id(),
                tenant: id(),
            },
            auth: Value::Null,
        };
        let task = open()
            .store
            .update(&c.owner, |a| {
                let (setup, task) = blocked(ask);
                *a = setup;
                Ok(task)
            })
            .await
            .unwrap();
        let runtime = open();
        let cmd = BotControl {
            action: if ask { "approve" } else { "recheck_policy" }.into(),
            task_id: task.task_id.clone(),
            expected_revision: task.revision,
            operation_id: Some(id()),
            approval_id: task.approval_id.clone(),
            ..Default::default()
        };
        for wrong in [
            BotControl {
                expected_revision: Some(0),
                ..cmd.clone()
            },
            BotControl {
                action: "retry".into(),
                ..cmd.clone()
            },
            BotControl {
                action: "approve".into(),
                approval_id: Some("forged".into()),
                ..cmd.clone()
            },
        ] {
            assert!(runtime.control(&c, wrong).await.is_err());
        }
        let (a, b) = tokio::join!(
            runtime.submit_control(&c, cmd.clone()),
            runtime.submit_control(&c, cmd.clone())
        );
        let receipt = a.unwrap().unwrap();
        assert_eq!(receipt.task_id, task.task_id);
        assert_eq!(b.unwrap(), Some(receipt.clone()));
        let next = runtime
            .store
            .update(&c.owner, |state| {
                state.claim()?.ok_or_else(|| "no policy call ready".into())
            })
            .await
            .unwrap();
        assert_eq!(next.task.task_id, task.task_id);
        assert!(next.task.failure.is_none() && next.task.blocked_tool.is_none());
        let Phase::Tool(call) = &next.phase else {
            panic!("missing proposal")
        };
        assert_eq!(call["call_id"], "one");
        assert_eq!(call["binding"], "original");
        assert_eq!(call["arguments"], json!({"path":"note","content":"hello"}));
        assert_eq!(call["approved_policy"].as_str(), ask.then_some("challenge"));
        assert!(call.get("pending_policy").is_none());
        // Lost execution response must never be transformed into a safe recheck.
        runtime
            .store
            .update(&c.owner, |state| {
                state.complete(&next, &Err("interrupted".into()))
            })
            .await
            .unwrap();
        drop(runtime);
        let runtime = open();
        let mut state = runtime.store.read(&c.owner).await.unwrap();
        let unknown = &state.jobs[&task.task_id].task;
        assert_eq!(unknown.state, BotState::Unknown);
        assert_eq!(
            unknown.failure.as_ref().unwrap().effect,
            EffectStatus::Unknown
        );
        assert!(state.claim().is_err());
        assert_eq!(
            runtime.submit_control(&c, cmd.clone()).await.unwrap(),
            Some(receipt)
        );
        assert!(runtime
            .control(
                &c,
                BotControl {
                    operation_id: Some(id()),
                    ..cmd
                }
            )
            .await
            .is_err());
    }
}

#[test]
fn cancellation_discards_the_undispatched_proposal_and_does_not_infer_success() {
    for ask in [false, true] {
        let (mut a, task) = blocked(ask);
        a.cancel(&task.task_id);
        let j = &a.jobs[&task.task_id];
        assert_eq!(j.task.state, BotState::Cancelled);
        assert!(
            j.task.blocked_tool.is_none() && j.task.failure.is_none() && j.blocked_call.is_none()
        );
        assert!(a.claim().is_err());
    }
}

#[tokio::test]
async fn provider_error_cannot_attest_that_a_workspace_call_never_started() {
    struct LostResponse;
    #[async_trait]
    impl Ports for LostResponse {
        async fn request(&self, _: &Caller, topic: &str, _: Value) -> Result<Value> {
            assert_eq!(topic, "tools.invoke");
            Err(workspace::CHANGED.to_owned())
        }
    }
    let c = Caller {
        owner: Owner {
            user: id(),
            tenant: id(),
        },
        auth: Value::Null,
    };
    let store = store::sqlite::open(":memory:".as_ref()).unwrap();
    let claim = store
        .update(&c.owner, |state| {
            let (mut account, mut claim) =
                working(Phase::Tool(json!({"tool":"write","call_id":"one"})));
            claim.config.workspace = ".".into();
            claim.config.tools = vec!["write".into()];
            claim.config.autonomous = Some(false);
            account
                .bots
                .insert(claim.config.id.clone(), claim.config.clone());
            account
                .jobs
                .insert(claim.task.task_id.clone(), claim.clone());
            *state = account;
            Ok(claim)
        })
        .await
        .unwrap();
    let rt = Runtime::new(store, Arc::new(LostResponse));
    let Err(metering::Failure::Other(reason)) = rt.dispatch(&c, &claim).await else {
        panic!("expected a transport failure")
    };
    let mut account = rt.store.read(&c.owner).await.unwrap();
    account.complete(&claim, &Err(reason)).unwrap();
    assert_eq!(
        account.jobs[&claim.task.task_id].task.state,
        BotState::Unknown
    );
}
