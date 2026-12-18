use super::*;

fn pending() -> (Account, String, Job) {
    let (mut a, root, child) = delegate("agent:peer");
    let launch = a.claim().unwrap().unwrap();
    let run = launch.bridge_command("start")["run_id"].clone();
    assert!(run.is_string());
    a.complete(&launch, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    let mut owner = a.jobs.remove(&root).unwrap();
    for text in ["first", "second"] {
        a.append(&mut owner, text).unwrap();
        a.observe(
            &mut owner,
            &json!({"action":"steer","task_id":child,"text":text}),
        )
        .unwrap();
    }
    a.save(owner);
    let poll = claim(&mut a, &child);
    assert!(poll.bridge_command("poll")["steer"].is_null());
    a.complete(&poll, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    let sent = claim(&mut a, &child);
    let command = sent.bridge_command("steer");
    assert_eq!(command["action"], "steer_submit");
    assert_eq!(command["message"], "first");
    assert_eq!(command["steer"]["run_id"], run);
    assert_eq!(command["steer"]["revision"], 1);
    (a, child, sent)
}

fn claim(a: &mut Account, id: &str) -> Job {
    a.jobs.get_mut(id).unwrap().due = 0;
    let j = a.claim().unwrap().unwrap();
    assert_eq!(j.task.task_id, id);
    j
}

fn accepted(j: &Job) -> Value {
    json!({"status":"running","steer":j.pending_steer,"steer_status":"accepted","steer_event_seq":23})
}

#[test]
fn steer_restarts_query_without_resubmitting_and_require_matching_proof() {
    let (mut a, child, sent) = pending();
    let proof = accepted(&sent);
    a.jobs.get_mut(&child).unwrap().due = 0;
    let mut a: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert!(a.claim().unwrap().is_none());
    for key in [
        "task_id",
        "target",
        "steer_id",
        "run_id",
        "digest",
        "revision",
        "event_seq",
    ] {
        let poll = claim(&mut a, &child);
        assert_eq!(poll.phase, Phase::Bridge("poll".into()));
        let query = poll.bridge_command("poll");
        assert_eq!(query["action"], "poll");
        assert_eq!(query["message"], "");
        assert_eq!(query["steer"], proof["steer"]);
        let mut bad = proof.clone();
        if key == "event_seq" {
            bad["steer_event_seq"] = Value::Null;
        } else {
            bad["steer"][key] = Value::Null;
        }
        a.complete(&poll, &Ok((bad, vec![]))).unwrap();
        let j = &a.jobs[&child];
        assert_eq!(j.task.requirements_revision, Some(0));
        assert_eq!(j.followups, vec!["first", "second"]);
        assert_eq!(
            j.task.steer_receipts.as_ref().unwrap()[0].status,
            BotSteerStatus::Unknown
        );
    }
    let poll = claim(&mut a, &child);
    a.complete(&poll, &Ok((proof.clone(), vec![]))).unwrap();
    assert_eq!(a.jobs[&child].task.requirements_revision, Some(1));
    let next = claim(&mut a, &child);
    assert_eq!(next.phase, Phase::Bridge("steer".into()));
    assert_eq!(next.bridge_command("steer")["message"], "second");
    assert_ne!(next.pending_steer, sent.pending_steer);
    // A duplicate receipt for the prior delivery cannot consume the next.
    a.complete(&next, &Ok((proof, vec![]))).unwrap();
    assert_eq!(a.jobs[&child].followups, vec!["second"]);
    let poll = claim(&mut a, &child);
    a.complete(&poll, &Ok((accepted(&next), vec![]))).unwrap();
    // Even an echoed new descriptor cannot reuse the previous event.
    assert_eq!(a.jobs[&child].task.requirements_revision, Some(1));
    let mut second = accepted(&next);
    second["steer_event_seq"] = json!(26);
    let poll = claim(&mut a, &child);
    a.complete(&poll, &Ok((second, vec![]))).unwrap();
    let job = &a.jobs[&child];
    assert_eq!(job.task.requirements_revision, Some(2));
    assert!(job.followups.is_empty());
    assert_eq!(
        job.audit
            .iter()
            .filter(|entry| entry["action"] == "steer_receipt"
                && entry["status"] == "accepted"
                && entry.get("message").is_none())
            .filter_map(|entry| entry["event_seq"].as_u64())
            .collect::<Vec<_>>(),
        vec![23, 26]
    );
    assert!(job
        .task
        .steer_receipts
        .as_ref()
        .unwrap()
        .iter()
        .all(|r| r.status == BotSteerStatus::Accepted));
}

#[test]
fn lost_steer_ack_and_rejection_are_not_task_results() {
    let (mut a, child, sent) = pending();
    a.complete(&sent, &Err("send interrupted".into())).unwrap();
    let poll = claim(&mut a, &child);
    assert_eq!(poll.phase, Phase::Bridge("poll".into()));
    let mut rejected = accepted(&sent);
    rejected["steer_status"] = json!("rejected");
    a.complete(&poll, &Ok((rejected, vec![]))).unwrap();
    let next = claim(&mut a, &child);
    assert_eq!(next.task.state, BotState::Running);
    assert_eq!(next.task.requirements_revision, Some(0));
    assert_eq!(
        next.task.steer_receipts.as_ref().unwrap()[0].status,
        BotSteerStatus::Rejected
    );
    assert_eq!(next.bridge_command("steer")["message"], "second");
    let mut queued = accepted(&next);
    queued["steer_status"] = json!("queued");
    a.complete(&next, &Ok((queued, vec![]))).unwrap();
    let final_poll = claim(&mut a, &child);
    a.complete(
        &final_poll,
        &Ok((json!({"status":"completed","text":"original"}), vec![])),
    )
    .unwrap();
    let finished = &a.jobs[&child];
    assert_eq!(finished.task.state, BotState::Completed);
    assert_eq!(finished.task.requirements_revision, Some(0));
    assert_eq!(
        finished.task.steer_receipts.as_ref().unwrap()[1].status,
        BotSteerStatus::Unknown
    );
}

#[test]
fn legacy_steer_cannot_turn_into_an_untracked_submission() {
    let (_, _, mut j) = pending();
    j.agent_run_id = None;
    j.pending_steer = None;
    j.task.steer_receipts = None;
    assert_eq!(j.bridge_command("steer")["action"], "poll");
    assert_eq!(j.bridge_command("steer")["message"], "");
    assert!(!j.prepare_steer());
}

#[test]
fn pending_steer_cannot_dismiss_an_approval_or_outrun_cancellation() {
    let (mut a, child, sent) = pending();
    let mut waiting = json!({"status":"waiting_approval","text":"Allow?","approval_id":"x"});
    a.complete(&sent, &Ok((waiting.clone(), vec![]))).unwrap();
    let poll = claim(&mut a, &child);
    assert_eq!(poll.phase, Phase::Bridge("poll".into()));
    assert_eq!(poll.task.state, BotState::WaitingApproval);
    assert_eq!(poll.task.requirements_revision, Some(0));
    assert_eq!(
        poll.bridge_command("poll")["steer"],
        json!(sent.pending_steer)
    );
    waiting["steer"] = json!(sent.pending_steer);
    waiting["steer_status"] = json!("accepted");
    waiting["steer_event_seq"] = json!(25);
    a.complete(&poll, &Ok((waiting, vec![]))).unwrap();
    let next = &a.jobs[&child];
    assert_eq!(next.task.requirements_revision, Some(1));
    assert_eq!(next.task.approval_id.as_deref(), Some("x"));
    assert_eq!(next.phase, Phase::Bridge("poll".into()));
    assert_eq!(next.task.state, BotState::WaitingApproval);
    assert!(next.pending_steer.is_none());

    let (mut a, child, sent) = pending();
    a.cancel(&child);
    assert!(!a.jobs[&child].holds(&sent));
    let cancel = claim(&mut a, &child);
    assert_eq!(cancel.phase, Phase::Bridge("cancel".into()));
    assert!(cancel.bridge_command("cancel")["steer"].is_null());
    let mut late = accepted(&sent);
    late["status"] = json!("cancelled");
    a.complete(&cancel, &Ok((late, vec![]))).unwrap();
    let job = &a.jobs[&child];
    assert_eq!(job.task.state, BotState::Cancelled);
    assert_eq!(job.task.requirements_revision, Some(0));
    let rows = job.task.steer_receipts.as_ref().unwrap();
    assert_eq!(rows[0].status, BotSteerStatus::Unknown);
    assert_eq!(rows[1].status, BotSteerStatus::Rejected);
}

#[test]
fn every_lifecycle_request_retains_the_original_private_run() {
    let (_, _, job) = pending();
    for verb in ["poll", "reconcile", "approve", "deny", "cancel", "steer"] {
        assert_eq!(job.bridge_command(verb)["run_id"], json!(job.agent_run_id));
    }
}
