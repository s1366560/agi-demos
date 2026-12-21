use super::*;

fn working(phase: Phase) -> (Account, Job) {
    let config = BotDefinition {
        id: "a".into(),
        name: "A".into(),
        timeout_seconds: 60,
        token_budget: 20000,
        concurrency: 2,
        ..Default::default()
    };
    let mut a = Account::default();
    a.bots.insert("a".into(), config.clone());
    let mut j = Job::new(config, Value::Null, "bot:a".into(), "work".into());
    j.phase = phase;
    a.save(j);
    let j = a.claim().unwrap().unwrap();
    (a, j)
}

#[path = "worker/policy_tests.rs"]
mod policy;

#[test]
fn only_confirmed_sandbox_non_start_returns_to_review() {
    for (execution, expected) in [
        ("not_started", BotState::Reviewing),
        ("unknown", BotState::Failed),
    ] {
        let (mut a, mut j) = working(Phase::Tool(json!({"tool":"bash","call_id":"c"})));
        j.config.tools = vec!["read".into(), "bash".into()];
        j.config.workspace = ".".into();
        a.bots.insert(j.config.id.clone(), j.config.clone());
        a.jobs.insert(j.task.task_id.clone(), j.clone());
        let response = json!({"denied":true, "code":"SANDBOX_UNAVAILABLE","execution":execution});
        a.complete(&j, &Ok((response, vec![]))).unwrap();
        let result = &a.jobs[&j.task.task_id];
        assert_eq!(result.task.state, expected);
        if execution == "not_started" {
            assert_eq!(result.phase, Phase::Review);
            assert!(result.input.last().unwrap().contains("not started"));
            assert_eq!(result.config.tools, j.config.tools);
        }
    }
}

#[test]
fn optional_catalogs_do_not_permanently_block_conversation() {
    let (_, mut job) = working(Phase::Decide);
    job.fence.clear();
    job.config.tools = vec!["mcp__sample__read".into()];
    let model_only = |_: &Value, topic: &str| topic == "llm.bot.generate";
    assert!(!job.eligible(now(), true, &model_only));
    assert!(job.eligible(now(), false, &model_only));
    job.phase = Phase::Tool(json!({"tool":"mcp__sample__read"}));
    assert!(!job.eligible(now(), false, &model_only));
}

#[test]
fn expired_lease_is_rejected_even_before_another_claim() {
    let (mut a, mut j) = working(Phase::Tool(json!({"tool":"write"})));
    j.due = now() - 1;
    a.jobs.insert(j.task.task_id.clone(), j.clone());
    assert_eq!(
        a.complete(&j, &Ok((json!({"output":"late"}), vec![]))),
        Err("stale lease".into())
    );
}
#[test]
fn expired_write_is_never_replayed_and_late_success_is_fenced() {
    let (mut a, j) = working(Phase::Tool(json!({"tool":"write"})));
    a.jobs.get_mut(&j.task.task_id).unwrap().due = 0;
    assert!(a.claim().unwrap().is_none());
    assert_eq!(a.jobs[&j.task.task_id].task.state, BotState::Unknown);
    assert_eq!(a.next_due(), None);
    // Store drops a failed CAS attempt and mutations on this clone.
    let late = a.complete(&j, &Ok((json!({"output":"late"}), vec![])));
    assert_eq!(late.unwrap_err(), "stale lease");
}
#[test]
fn reclaimed_model_lease_cannot_apply_a_late_decision() {
    let (mut a, j) = working(Phase::Decide);
    let stale = a.jobs.get_mut(&j.task.task_id).unwrap();
    stale.due = 0;
    stale.inference_started = true;
    let next = a.claim().unwrap().unwrap();
    assert_ne!(next.fence, j.fence);
    assert!(!next.inference_started);
    let mut late: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert!(late
        .complete(&j, &Ok((json!({"arguments":{"action":"answer"}}), vec![])))
        .is_err());
    assert!(a.jobs[&j.task.task_id].holds(&next));
}
#[test]
fn expired_model_leases_are_replaced() {
    let (mut a, j) = working(Phase::Decide);
    a.jobs.get_mut(&j.task.task_id).unwrap().due = 0;
    let claim = a.claim().unwrap().unwrap();
    assert_ne!(claim.fence, j.fence);
    assert_eq!(claim.task.request_id, j.task.request_id);
}
#[test]
fn sender_cannot_delegate_to_itself_or_a_forged_agent() {
    let (mut a, mut j) = working(Phase::Decide);
    j.config.max_depth = 3;
    for target in ["bot:a", "agent:root", "acp:unknown"] {
        let decision = json!({"arguments":{"action":"delegate","assignments":[{"objective":"oops","target":target}]}});
        assert!(a.decide(&mut j, decision, &[]).is_err());
        assert_eq!(a.jobs.len(), 1);
    }
}

#[test]
fn local_work_outlives_legacy_deadline_steps_and_usage() {
    let (mut account, first) = working(Phase::Review);
    let id = &first.task.task_id;
    let old = account.jobs.get_mut(id).unwrap();
    old.fence.clear();
    old.due = 0;
    old.deadline = 1;
    old.steps = 45;
    old.task.tokens = 91_000;
    let claim = account.claim().unwrap().expect("continue working");
    let reply = json!({"usage":1100,"arguments":{"action":"answer","verified":true,"text":"delivered","verification":"checked evidence"}});
    account.complete(&claim, &Ok((reply, vec![]))).unwrap();
    let job = &account.jobs[id];
    assert_eq!(job.task.state, BotState::Completed);
    assert_eq!(job.task.tokens, 92_100);
    assert_eq!(job.steps, 46);
}

#[test]
fn incomplete_search_is_corrected_before_dispatch() {
    let (mut account, mut j) = working(Phase::Review);
    j.config.workspace = ".".into();
    j.config.tools = vec!["grep".into()];
    account.bots.insert("a".into(), j.config.clone());
    let tools = [
        json!({"name":"grep","parameters":{"type":"object","required":["pattern"],"properties":{"pattern":{"type":"string","minLength":1}}}}),
    ];
    let missing = json!({"usage":9119,"arguments":{"action":"tool","tool":"grep","announce":true,"text":"not executed"}});
    account.decide(&mut j, missing.clone(), &tools).unwrap();
    assert_eq!(j.phase, Phase::Review);
    assert_eq!(j.task.tokens, 9119);
    assert!(j.task.approval_id.is_none() && j.task.progress.is_empty());
    assert_eq!(j.audit.last().unwrap()["action"], "tool_arguments_required");
    let prompt = account.prompt(&j, &tools, "");
    assert!(prompt["prompt"].as_str().unwrap().contains("No tool ran"));
    let mut invalid = j.clone();
    assert!(account.decide(&mut invalid, missing, &tools).is_err());
    assert_eq!(invalid.task.tokens, 18238);
    let valid = json!({"usage":1700,"arguments":{"action":"tool","tool":"grep","arguments":{"pattern":"example"},"text":"searching"}});
    account.decide(&mut j, valid, &tools).unwrap();
    assert!(matches!(&j.phase,Phase::Tool(v) if v["arguments"]["pattern"]=="example"));
    assert_eq!(j.task.tokens, 10819);
}

#[test]
fn retry_prompt_depends_on_effects_not_model_usage() {
    let (mut account, mut j) = working(Phase::Review);
    j.task.tokens = 320_000;
    j.audit.push(json!({"action":"tool","tool":"list"}));
    j.audit.push(json!({"action":"tool","tool":"grep"}));
    account.finish(&mut j, BotState::Failed, "invalid tool arguments");
    j.project_retry();
    assert_eq!(j.task.retry_requires_confirmation, Some(false));
    for event in [
        json!({"action":"delegate"}),
        json!({"action":"tool","tool":"write"}),
        json!({"tool":"mcp__x"}),
        json!({"action":"tool"}),
    ] {
        let mut prior = j.clone();
        prior.audit.insert(0, event);
        prior.project_retry();
        assert_eq!(prior.task.retry_requires_confirmation, Some(true));
    }
}

#[test]
fn missing_tool_name_can_be_corrected_after_restart() {
    let (mut a, mut j) = working(Phase::Review);
    let tools = [json!({"name":"read","parameters":{"type":"object","required":["path"]}})];
    let missing = json!({"usage":8558,"arguments":{"action":"tool","text":"plan"}});
    a.decide(&mut j, missing, &tools).unwrap();
    let mut j: Job = serde_json::from_slice(&serde_json::to_vec(&j).unwrap()).unwrap();
    assert_eq!(j.phase, Phase::Review);
    assert_eq!(j.task.tokens, 8558);
    assert!(j.task.progress.is_empty());
    let prompt = a.prompt(&j, &tools, "");
    let schema = &prompt["tool"]["parameters"];
    for key in ["tool", "arguments"] {
        assert!(schema["required"].as_array().unwrap().contains(&json!(key)));
    }
    j.audit.push(json!({"action":"context"}));
    let done = json!({"arguments":{"action":"answer","verified":true,"tool":"","arguments":{},"verification":"existing evidence","text":"done"}});
    a.decide(&mut j, done, &tools).unwrap();
    assert_eq!(j.task.state, BotState::Completed);
}

#[test]
fn discarded_multiple_decisions_resume_the_same_job_without_running_a_tool() {
    let (mut account, claim) = working(Phase::Review);
    let id = &claim.task.task_id;
    account.jobs.get_mut(id).unwrap().inference_started = true;
    account
        .complete(&claim, &Err("MULTIPLE_DECISION_CALLS".into()))
        .unwrap();
    let mut account: Account =
        serde_json::from_slice(&serde_json::to_vec(&account).unwrap()).unwrap();
    let j = &account.jobs[id];
    assert_eq!(j.phase, Phase::Review);
    assert!(j.task.approval_id.is_none());
    assert_eq!(j.audit.last().unwrap()["action"], "decision_rejected");
    assert!(account.prompt(j, &[], "")["prompt"]
        .as_str()
        .unwrap()
        .contains("one bot_decide"));
    let next = account.claim().unwrap().unwrap();
    let good = json!({"arguments":{"action":"answer","text":"delivered","verified":true,"verification":"source checked"}});
    account.complete(&next, &Ok((good, vec![]))).unwrap();
    assert_eq!(account.jobs[id].task.state, BotState::Completed);
    assert_eq!(account.jobs.len(), 1);
}

#[test]
fn malformed_output_never_reissues_effects_or_loops_without_progress() {
    for phase in [Phase::Review, Phase::Tool(json!({"tool":"write"}))] {
        let (mut a, first) = working(phase.clone());
        let err = Err("MULTIPLE_DECISION_CALLS".into());
        a.jobs
            .get_mut(&first.task.task_id)
            .unwrap()
            .inference_started = phase == Phase::Review;
        a.complete(&first, &err).unwrap();
        if phase == Phase::Review {
            let second = a.claim().unwrap().unwrap();
            a.jobs
                .get_mut(&second.task.task_id)
                .unwrap()
                .inference_started = true;
            a.complete(&second, &err).unwrap();
            assert_eq!(a.jobs[&first.task.task_id].task.state, BotState::Failed);
        } else {
            assert_eq!(a.jobs[&first.task.task_id].task.state, BotState::Unknown);
        }
        assert!(a.next_due().is_none());
    }
}

#[test]
fn repository_scope_is_not_downgraded_to_a_sample_by_a_verified_answer() {
    let (mut a, mut j) = working(Phase::Decide);
    j.config.workspace = ".".into();
    j.config.tools = vec!["read".into(), "list".into()];
    a.bots.insert(j.config.id.clone(), j.config.clone());
    let tools = [
        json!({"name":"read","binding":"r"}),
        json!({"name":"list","binding":"l"}),
    ];
    let premature = json!({"arguments":{"work_scope":"repository","action":"answer","verified":true,
        "verification":"one partial read","text":"single-file sample"}});
    a.decide(&mut j, premature.clone(), &tools).unwrap();
    assert_eq!(j.phase, Phase::Review);
    assert_ne!(j.task.state, BotState::Completed);
    assert!(a.decide(&mut j, premature, &tools).is_err());
    assert!(!a.events.iter().any(|e| e.kind == BotKind::Result));
}

#[test]
fn acp_preflight_rejection_differs_from_lost_dispatch() {
    for (action, lost, state) in [
        ("start", false, BotState::Failed),
        ("start", true, BotState::Unknown),
        ("poll", false, BotState::Unknown),
    ] {
        let (mut a, mut j) = working(Phase::Bridge(action.into()));
        j.task.target = "acp:review".into();
        a.jobs.insert(j.task.task_id.clone(), j.clone());
        let reply = if lost {
            Err("dispatch interrupted".to_owned())
        } else {
            Ok((
                json!({"execution":"not_started","code":"ACP_SNAPSHOT_REJECTED"}),
                vec![],
            ))
        };
        a.complete(&j, &reply).unwrap();
        let task = &a.jobs[&j.task.task_id].task;
        assert_eq!(task.state, state);
        let failure = task.failure.as_ref().unwrap();
        if state == BotState::Failed {
            assert_eq!(failure.code, "ACP_SNAPSHOT_REJECTED");
            assert_eq!(
                failure.effect,
                agistack_contracts::recovery::EffectStatus::None
            );
        } else {
            assert_eq!(failure.code, "OUTCOME_UNKNOWN");
        }
    }
}

#[tokio::test]
async fn bridge_dispatch_rechecks_ownership_and_grants_after_async_routing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    #[derive(Default)]
    struct Routing {
        entered: Notify,
        resume: Notify,
        revoked: AtomicBool,
        sent: AtomicBool,
    }
    #[async_trait]
    impl Ports for Routing {
        fn authorized(&self, _: &Caller, _: &str) -> bool {
            !self.revoked.load(Ordering::SeqCst)
        }

        async fn delegation_topic(&self, _: &Caller, _: &str) -> Result<String> {
            self.entered.notify_one();
            self.resume.notified().await;
            Ok("bot.agent.v1".into())
        }

        async fn request(&self, _: &Caller, _: &str, _: Value) -> Result<Value> {
            self.sent.store(true, Ordering::SeqCst);
            Ok(json!({"status":"running"}))
        }
    }
    let caller = Caller {
        owner: Owner {
            tenant: "test".into(),
            user: id(),
        },
        auth: Value::Null,
    };
    for (action, change) in [
        ("start", "cancel"),
        ("approve", "revoke"),
        ("approve", "none"),
    ] {
        let ports = Arc::new(Routing::default());
        let store = store::sqlite::open(":memory:".as_ref()).unwrap();
        let job = store
            .update(&caller.owner, |account| {
                let (mut a, mut j) = working(Phase::Bridge(action.into()));
                j.task.target = "agent:peer".into();
                j.task.state = BotState::Running;
                a.jobs.insert(j.task.task_id.clone(), j.clone());
                *account = a;
                Ok(j)
            })
            .await
            .unwrap();
        let rt = Runtime::new(store, ports.clone());
        let request = rt.dispatch(&caller, &job);
        tokio::pin!(request);
        tokio::select! {
            _ = ports.entered.notified() => (),
            _ = &mut request => panic!("bridge bypassed routing"),
        }
        if change == "cancel" {
            rt.control(
                &caller,
                BotControl {
                    action: "cancel".into(),
                    task_id: job.task.task_id.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        } else if change == "revoke" {
            ports.revoked.store(true, Ordering::SeqCst);
        }
        ports.resume.notify_one();
        let result = request.await;
        assert_eq!(
            ports.sent.load(Ordering::SeqCst),
            change == "none",
            "{change}"
        );
        assert_eq!(result.is_ok(), change == "none");
    }
}

#[test]
fn only_the_existing_channel_can_continue_without_the_publication_ticket() {
    let (mut account, mut job) = working(Phase::Bridge("start".into()));
    job.claim_bridge(Some("live"), now());
    let scope = ClaimScope::Continuing("live");
    assert!(!scope.accepts(&job, now()));
    for action in ["approve", "deny", "steer", "cancel", "poll"] {
        job.phase = Phase::Bridge(action.into());
        assert!(scope.accepts(&job, now()));
        assert!(!ClaimScope::Continuing("elsewhere").accepts(&job, now()));
    }
    for phase in [
        Phase::Bridge("start".into()),
        Phase::Decide,
        Phase::Tool(json!({})),
    ] {
        job.phase = phase;
        job.fence.clear();
        job.due = 0;
        account.jobs.insert(job.task.task_id.clone(), job.clone());
        assert!(account
            .claim_scoped(scope, false, false, |_, _| true)
            .is_err());
        assert!(account.jobs[&job.task.task_id].fence.is_empty());
    }
    job.phase = Phase::Bridge("poll".into());
    job.bridge_owner.as_mut().unwrap().heartbeat = 0;
    job.claim_bridge(Some("elsewhere"), now());
    assert!(!scope.accepts(&job, now()));
}

#[tokio::test]
async fn orphaned_private_channel_stops_only_after_durable_takeover() {
    #[derive(Default)]
    struct Peer(std::sync::Mutex<Vec<Value>>);
    #[async_trait]
    impl Ports for Peer {
        async fn request(&self, _: &Caller, topic: &str, input: Value) -> Result<Value> {
            assert_eq!(topic, "bot.agent.v1");
            self.0.lock().unwrap().push(input);
            Ok(json!({"status":"cancelled"}))
        }
    }
    let peer = Arc::new(Peer::default());
    let rt = Runtime::new(
        store::sqlite::open(":memory:".as_ref()).unwrap(),
        peer.clone(),
    );
    let owner = Owner {
        tenant: "test".into(),
        user: id(),
    };
    let channel = rt
        .store
        .update(&owner, |a| {
            let (mut state, mut job) = working(Phase::Bridge("start".into()));
            job.task.target = "agent:peer".into();
            job.task.state = BotState::Running;
            job.claim_bridge(Some("original"), now());
            let channel = ownership::Channel::launched(&owner, &job).unwrap();
            job.phase = Phase::Bridge("poll".into());
            state.jobs.insert(job.task.task_id.clone(), job);
            *a = state;
            Ok(channel)
        })
        .await
        .unwrap();
    assert!(channel.live(&rt).await);
    assert!(peer.0.lock().unwrap().is_empty());
    let id = rt
        .store
        .update(&owner, |a| {
            let job = a.jobs.values_mut().next().unwrap();
            job.claim_bridge(Some("replacement"), now());
            Ok(job.task.task_id.clone())
        })
        .await
        .unwrap();
    assert!(!channel.live(&rt).await);
    let after = rt.store.read(&owner).await.unwrap();
    assert_eq!(after.jobs[&id].bridge_epoch(), Some(("replacement", 2)));
    let stopped = peer.0.lock().unwrap();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["action"], "cancel");
    assert_eq!(stopped[0]["task_id"], id);
}
