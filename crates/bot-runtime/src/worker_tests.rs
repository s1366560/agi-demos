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
fn dispatched_model_lease_requires_explicit_retry() {
    let (mut a, j) = working(Phase::Decide);
    let stale = a.jobs.get_mut(&j.task.task_id).unwrap();
    stale.due = 0;
    stale.inference_started = true;
    assert!(a.claim().unwrap().is_none());
    assert_eq!(a.jobs[&j.task.task_id].task.state, BotState::Failed);
    assert_eq!(a.next_due(), None);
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
