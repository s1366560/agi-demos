use super::*;

fn query(a: &Account, ids: &[String]) -> Job {
    let mut j = a.new_job(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        "verify the new figures".into(),
    );
    j.context.origin = Some(id());
    j.context.offered_tasks = Some(ids.to_vec());
    j.offered_revisions = ids
        .iter()
        .map(|key| (key.clone(), a.jobs[key].task.revision.unwrap()))
        .collect();
    j
}

#[test]
fn ask_for_target_instead_of_guessing_and_recheck_selection() {
    let (mut a, j) = setup();
    let (_, k) = setup();
    let ids = [j.task.task_id.clone(), k.task.task_id.clone()];
    a.save(j);
    a.save(k);
    let mut choice = query(&a, &ids);
    a.decide(
        &mut choice,
        json!({"arguments":{"action":"append","text":"updated"}}),
        &[],
    )
    .unwrap();
    assert_eq!(choice.task.state, BotState::WaitingInput);
    assert_eq!(
        choice.task.related_candidates.as_deref(),
        Some(ids.as_slice())
    );
    assert!(ids.iter().all(|id| a.jobs[id].input.is_empty()));
    let task_id = choice.task.task_id.clone();
    a.save(choice);
    let expected_revision = a.jobs[&task_id].task.revision;
    let mut choice = a.jobs.remove(&task_id).unwrap();
    let cmd = BotControl {
        action: "select_target".into(),
        task_id,
        expected_revision,
        operation_id: Some("manual".into()),
        related_task_id: Some(ids[0].clone()),
        ..Default::default()
    };
    let mut stale = a.jobs.remove(&ids[0]).unwrap();
    a.append(&mut stale, "other update").unwrap();
    a.save(stale);
    assert!(a.select_target(&mut choice, &cmd).is_err());
    assert_eq!(a.jobs[&ids[0]].context.revision, 1);
    a.select_target(
        &mut choice,
        &BotControl {
            related_task_id: Some(ids[1].clone()),
            ..cmd
        },
    )
    .unwrap();
    assert_eq!(choice.task.state, BotState::Completed);
    assert!(choice.task.pending_control.is_none());
    assert_eq!(choice.task.control_action.as_deref(), Some("append"));
    assert_eq!(
        choice.task.related_task_id.as_deref(),
        Some(ids[1].as_str())
    );
    assert_eq!(a.jobs[&ids[1]].context.revision, 1);
    assert!(a.jobs[&ids[1]].input[0].contains("verify the new figures"));
}

#[test]
fn control_never_retargets_closed_foreign_or_already_executing_work() {
    for kind in ["closed", "foreign", "executed", "one-shot"] {
        let (mut a, mut owner) = setup();
        let target = owner.task.task_id.clone();
        if kind == "closed" {
            a.finish(&mut owner, BotState::Completed, "checked");
        }
        if kind == "foreign" {
            owner.task.conversation_id = "room:other".into();
        }
        a.save(owner);
        let mut choice = query(&a, std::slice::from_ref(&target));
        if kind == "executed" {
            choice.audit.push(json!({"action":"tool"}));
        }
        if kind == "one-shot" {
            choice.once_workspace = true;
        }
        let before = a.jobs[&target].task.state;
        a.decide(
            &mut choice,
            json!({"arguments":{"action":"cancel","task_id":target,"text":""}}),
            &[],
        )
        .unwrap();
        assert_eq!(choice.task.state, BotState::WaitingInput);
        assert_eq!(a.jobs[&target].task.state, before);
        assert!(choice.task.related_candidates.is_none());
    }
}

#[test]
fn missing_answer_evidence_pauses_without_a_second_billable_dispatch() {
    let (mut a, mut job) = setup();
    let d = json!({"arguments":{"action":"answer","text":"unverified","verified":true}});
    let direct = crate::reasoning::contract(false, true);
    // A missing conditional field must reach the runtime, which can save
    // the draft and pause. Wrong types are still rejected at the boundary.
    agistack_runtime::validate_json_schema(&direct["parameters"], &d["arguments"], "$").unwrap();
    a.decide(&mut job, d, &[]).unwrap();
    assert_eq!(job.task.state, BotState::WaitingInput);
    assert!(!job.runnable());
    assert!(job.input.iter().any(|v| v.contains("unverified")));
    assert!(!a.events.iter().any(|e| e.kind == BotKind::Result));
}

#[test]
fn first_report_does_not_cancel_a_queued_supplement() {
    let (mut a, root, bot, peer) = team(true);
    let mut parent = a.jobs.remove(&root).unwrap();
    a.append(&mut parent, "recheck totals").unwrap();
    a.save(parent);
    end(&mut a, &peer, BotState::Completed, "ready");
    let mut a: Account = serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
    let mut parent = a.jobs.remove(&root).unwrap();
    assert_eq!(parent.phase, Phase::Observe);
    assert!(parent.pending_supplement);
    assert_eq!(
        parent
            .audit
            .iter()
            .filter(|e| e["action"] == "first_report")
            .count(),
        1
    );
    a.observe(
        &mut parent,
        &json!({"action":"steer","text":"recheck totals","task_id":bot}),
    )
    .unwrap();
    assert!(!parent.pending_supplement);
    assert_eq!(a.jobs[&bot].task.requirements_revision, Some(1));
    assert_eq!(a.events.last().unwrap().requirements_revision, Some(1));
}

#[test]
fn single_review_reports_an_actual_receipt_once_before_acceptance() {
    let (mut a, mut parent) = setup();
    a.decide(
        &mut parent,
        json!({"arguments":{"action":"delegate","report_first":"en","text":"check",
        "assignments":[{"target":"bot:b","objective":"proof"}]}}),
        &[],
    )
    .unwrap();
    let peer = a.jobs.keys().next().unwrap().clone();
    let root = parent.task.task_id.clone();
    a.save(parent);
    end(&mut a, &peer, BotState::Completed, "reviewed");
    assert_eq!(a.jobs[&root].phase, Phase::Review);
    assert_eq!(a.jobs[&root].task.satisfied_reviews, Some(1));
    assert_eq!(a.events.last().unwrap().kind, BotKind::Progress);
    assert!(a.events.last().unwrap().in_chat());
    assert!(!a
        .events
        .last()
        .unwrap()
        .payload
        .text
        .contains("Still pending"));
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Completed);
    assert_eq!(
        a.jobs[&root]
            .audit
            .iter()
            .filter(|e| e["action"] == "first_report")
            .count(),
        1
    );
}

#[test]
fn observer_can_forward_the_exact_requirement_it_was_shown() {
    let (mut a, root, child) = delegate("agent:peer");
    let mut parent = a.jobs.remove(&root).unwrap();
    parent.context.guarded = true;
    let correction = "更正：C 组成功数改为 32，总数仍为 80。";
    a.append(&mut parent, correction).unwrap();
    assert_eq!(parent.phase, Phase::Observe);
    let (requirements, _, _) = parent.context_inputs();
    let latest = requirements.last().unwrap();
    assert_eq!(latest["source"], "user");
    assert_eq!(latest["revision"], parent.context.revision);
    let steer = |text: &str| json!({"action":"steer","task_id":child,"text":text});
    assert!(a.observe(&mut parent, &steer("C 组改为 32/80")).is_err());
    a.observe(&mut parent, &steer(latest["text"].as_str().unwrap()))
        .unwrap();
    assert_eq!(a.jobs[&child].followups, vec![correction]);
}

#[test]
fn superseded_supplement_is_not_forwarded_or_enqueued_twice() {
    let (mut a, root, child) = delegate("agent:peer");
    let mut parent = a.jobs.remove(&root).unwrap();
    parent.context.guarded = true;
    a.append(&mut parent, "first").unwrap();
    a.append(&mut parent, "second").unwrap();
    let steer = |text: &str| json!({"action":"steer","task_id":child,"text":text});
    assert!(a.observe(&mut parent, &steer("first")).is_err());
    a.observe(&mut parent, &steer("second")).unwrap();
    a.observe(&mut parent, &steer("second")).unwrap();
    assert_eq!(a.jobs[&child].followups, vec!["second"]);
    assert_eq!(a.jobs[&child].task.requirements_revision, Some(0));
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.task_id == child && e.kind == BotKind::Message)
            .count(),
        1
    );
}

#[test]
fn changed_requirements_invalidate_an_undispatched_write_proposal() {
    let (mut a, mut j) = setup();
    j.config.workspace = ".".into();
    j.config.tools = vec!["write".into()];
    a.bots.insert(j.config.id.clone(), j.config.clone());
    a.decide(
        &mut j,
        json!({"arguments":{"action":"tool","text":"proposal","tool":"write",
        "arguments":{"path":"example","content":"old"}}}),
        &[json!({"name":"write","binding":"current"})],
    )
    .unwrap();
    assert_eq!(j.task.state, BotState::WaitingApproval);
    assert!(j.task.approval_id.is_some());
    let details = j.task.approval.as_ref().unwrap();
    assert_eq!(details.kind, BotApprovalKind::Tool);
    assert_eq!(details.tool.as_deref(), Some("write"));
    assert_eq!(details.target, j.task.target);
    a.append(&mut j, "new wording").unwrap();
    assert!(j.task.approval.is_none());
    assert_eq!(j.phase, Phase::Decide);
    assert!(j.task.approval_id.is_none());
    assert!(j.task.approval_text.is_empty());
}

#[test]
fn a_revoked_reviewer_cannot_supply_a_prior_result_to_the_successor() {
    let (mut a, root, child, peer) = team(true);
    end(&mut a, &child, BotState::Completed, "private evidence");
    end(&mut a, &peer, BotState::Failed, "no result");
    accept(&mut a, &root);
    let mut first = a.jobs.remove(&root).unwrap();
    let mut next = a.new_job(
        first.config.clone(),
        Value::Null,
        "bot:lead".into(),
        first.task.objective.clone(),
    );
    next.task.retry_of = Some(root);
    a.inherit_reviews(&mut first, &mut next).unwrap();
    assert!(a
        .review_context(&next)
        .iter()
        .any(|r| r["evidence"] == "private evidence"));
    a.bots.get_mut("b").unwrap().disabled = true;
    assert!(!a
        .review_context(&next)
        .iter()
        .any(|r| r["evidence"] == "private evidence"));
    assert!(a.missing_inherited_review(&next));
}

#[test]
fn legacy_failure_with_an_unrecoverable_plan_stays_blocked() {
    let (mut a, root, child) = delegate("bot:b");
    end(&mut a, &child, BotState::Failed, "missing");
    accept(&mut a, &root);
    let mut first = a.jobs.remove(&root).unwrap();
    assert_eq!(
        first.task.failure.as_ref().unwrap().code,
        "REQUIRED_REVIEW_MISSING"
    );
    // Model the legacy journal after eviction of the old peer details.
    first.reviews.clear();
    first.task.required_reviews = None;
    a.jobs.remove(&child);
    let mut next = a.new_job(
        first.config.clone(),
        Value::Null,
        "bot:lead".into(),
        first.task.objective.clone(),
    );
    assert!(a.inherit_reviews(&mut first, &mut next).is_err());
}

#[test]
fn scope_updates_wait_for_explicit_window_resume() {
    let (mut a, mut j) = setup();
    let block = BotBudgetBlock {
        reason: "window".into(),
        ..Default::default()
    };
    a.pause_budget(&mut j, &block);
    a.append(&mut j, "use only the first file").unwrap();
    assert_eq!(j.task.state, BotState::WaitingInput);
    assert_eq!(j.context.revision, 1);
    assert_eq!(j.task.budget_block.as_ref(), Some(&block));
    assert!(!j.runnable());
}

#[test]
fn saved_billed_decision_is_not_overwritten_by_a_supplement() {
    let (mut a, mut j) = setup();
    let d = json!({"action":"answer","text":"partial","verification":"basis","verified":true});
    j.context.billed = Some(
        serde_json::from_value(json!({
            "arguments":d,"revision":j.context.revision,"tool_binding":null,"confirmed":false
        }))
        .unwrap(),
    );
    j.set(BotState::WaitingInput, Phase::Idle);
    assert!(a.append(&mut j, "unrelated instruction").is_err());
    assert_eq!(j.context.revision, 0);
    assert!(j.context.billed.is_some());
    assert_eq!(j.task.state, BotState::WaitingInput);
}

#[test]
fn successful_legacy_sibling_is_not_the_missing_review() {
    let (mut a, root, bot, peer) = team(true);
    end(&mut a, &bot, BotState::Completed, "partial");
    end(&mut a, &peer, BotState::Failed, "missing");
    accept(&mut a, &root);
    let mut previous = a.jobs.remove(&root).unwrap();
    previous.reviews.clear();
    previous.task.required_reviews = None;
    a.jobs.remove(&peer);
    let mut next = a.new_job(
        previous.config.clone(),
        Value::Null,
        "bot:lead".into(),
        previous.task.objective.clone(),
    );
    assert!(a.inherit_reviews(&mut previous, &mut next).is_err());
    assert_eq!(previous.reviews.len(), 1);
}

fn questions() -> (Account, Job, [String; 2]) {
    let (mut a, mut first) = setup();
    let (_, mut second) = setup();
    let ids = [first.task.task_id.clone(), second.task.task_id.clone()];
    for (job, prompt) in [
        (&mut first, "Which package?"),
        (&mut second, "Which language?"),
    ] {
        a.decide(
            job,
            json!({"arguments":{"action":"ask","text":prompt}}),
            &[],
        )
        .unwrap();
        a.save(job.clone());
    }
    let mut incoming = query(&a, &ids);
    incoming.history_before = a.seq + 1;
    incoming.task.objective = "Both packages".into();
    for key in &ids {
        let q = a.question_for(&incoming, &a.jobs[key]).unwrap();
        incoming
            .context
            .offered_questions
            .insert(key.clone(), q.message_id);
    }
    (a, incoming, ids)
}

#[test]
fn answer_resumes_the_selected_older_question_once_and_never_executes_a_proposed_tool() {
    let (mut a, mut reply, [older, newer]) = questions();
    let mut concurrent = reply.clone();
    let pick = json!({"arguments":{"reply_to_question":older,"action":"tool","tool":"write","text":"Scope confirmed"}});
    a.decide(&mut reply, pick.clone(), &[]).unwrap();
    let root = &a.jobs[&older];
    assert_eq!(root.task.state, BotState::Planning);
    assert_eq!(root.context.revision, 1);
    assert!(!root.can_route_control());
    assert_eq!(root.input[0], "Which package?");
    assert!(root.input[1].contains("Both packages"));
    assert!(!root.input.iter().any(|s| s.contains("Scope confirmed")));
    assert_eq!(reply.task.related_task_id.as_deref(), Some(older.as_str()));
    assert!(reply.task.result.is_empty());
    assert_eq!(a.jobs[&newer].task.state, BotState::WaitingInput);
    a.decide(&mut concurrent, pick, &[]).unwrap();
    assert!(concurrent.task.related_task_id.is_none());
    assert_eq!(a.jobs[&older].context.revision, 1);
    assert!(a.jobs[&newer].input.is_empty());
}

#[test]
fn ambiguous_answers_require_selection_and_never_route_by_recency() {
    let (mut a, mut reply, ids) = questions();
    a.decide(
        &mut reply,
        json!({"arguments":{"reply_to_question":"ambiguous","action":"append","text":""}}),
        &[],
    )
    .unwrap();
    assert_eq!(reply.task.pending_control.as_deref(), Some("append"));
    let candidates = reply.task.related_candidates.as_ref().unwrap();
    assert_eq!(candidates.len(), 2);
    assert!(ids
        .iter()
        .all(|id| candidates.contains(id) && a.jobs[id].input.is_empty()));
}

#[test]
fn a_question_must_precede_the_reply_and_still_match_the_offered_revision() {
    let (mut a, mut reply, [older, newer]) = questions();
    let q = a.jobs[&older].context.question.clone().unwrap();
    reply.history_before = q.seq;
    assert!(a.question_for(&reply, &a.jobs[&older]).is_none());
    reply.history_before = a.seq + 1;
    let mut changed = a.jobs.remove(&older).unwrap();
    changed.context.question = None;
    assert_eq!(a.open_question(&changed).unwrap().message_id, q.message_id);
    changed.last_message_id = Some(id());
    assert!(a.open_question(&changed).is_none());
    changed.context.question = Some(q);
    changed.last_message_id = changed
        .context
        .question
        .as_ref()
        .map(|v| v.message_id.clone());
    a.save(changed);
    a.decide(
        &mut reply,
        json!({"arguments":{"reply_to_question":older,"action":"append","text":""}}),
        &[],
    )
    .unwrap();
    assert!(a.jobs[&older].input.is_empty() && a.jobs[&newer].input.is_empty());
    assert!(reply.task.related_task_id.is_none());
}

#[test]
fn no_question_for_revoked_private_or_cross_conversation_work() {
    let (mut a, mut reply, [key, _]) = questions();
    let mut other = a.jobs.remove(&key).unwrap();
    other.task.conversation_id = "room:other".into();
    assert!(a.question_for(&reply, &other).is_none());
    other.task.conversation_id = reply.task.conversation_id.clone();
    other.once_workspace = true;
    assert!(a.question_for(&reply, &other).is_none());
    other.once_workspace = false;
    reply.task.memory_receipt = Some(Default::default());
    assert!(a.question_for(&reply, &other).is_none());
    reply.task.memory_receipt = None;
    a.bots.get_mut("lead").unwrap().disabled = true;
    assert!(a.question_for(&reply, &other).is_none());
}
