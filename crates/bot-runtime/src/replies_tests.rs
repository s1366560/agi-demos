use super::*;

fn setup() -> (Account, Job) {
    let cfg = BotDefinition {
        id: "lead".into(),
        name: "A".into(),
        timeout_seconds: 600,
        token_budget: 40000,
        max_depth: 3,
        concurrency: 1,
        targets: vec!["acp:peer".into(), "bot:b".into(), "agent:peer".into()],
        ..Default::default()
    };
    let mut a = Account::default();
    a.bots.insert("lead".into(), cfg.clone());
    a.bots.insert(
        "b".into(),
        BotDefinition {
            id: "b".into(),
            ..cfg.clone()
        },
    );
    let mut parent = Job::new(cfg, Value::Null, "bot:lead".into(), "work".into());
    parent.set(BotState::Planning, Phase::Decide);
    (a, parent)
}

fn delegate(target: &str) -> (Account, String, String) {
    let (mut a, mut parent) = setup();
    let root = parent.task.task_id.clone();
    a.decide(&mut parent,json!({"arguments":{"action":"delegate","text":"I will verify","assignments":[{"target":target,"objective":"check"}]}}),&[]).unwrap();
    let child = a.jobs.keys().next().unwrap().clone();
    a.save(parent);
    (a, root, child)
}

#[test]
fn hidden_receipt_visible_progress_and_event_order() {
    let (mut a, mut j) = setup();
    a.emit(&mut j, BotKind::Accepted, "");
    a.decide(&mut j,json!({"arguments":{"action":"delegate","text":"I will verify","assignments":[{"target":"bot:b","objective":"check"}]}}), &[]).unwrap();
    assert_eq!(a.events[0].visible, Some(false));
    assert_eq!(a.events[1].kind, BotKind::Progress);
    assert_eq!(a.events[1].visible, Some(true));
    assert_eq!(a.events[2].kind, BotKind::Delegate);
    assert_eq!(a.events[2].audience, Some(BotAudience::Agent));
    assert_eq!(a.events[2].visible, Some(true));
    a.save(j);
    let child = a.claim().unwrap().unwrap();
    assert_eq!(a.events[3].kind, BotKind::Accepted);
    assert_eq!(a.events[3].visible, Some(false));
    a.complete(
        &child,
        &Ok((
            json!({"arguments":{"action":"ask","text":"Need data"}}),
            vec![],
        )),
    )
    .unwrap();
    assert_eq!(a.events[4].visible, Some(true));
    let observation = a.claim().unwrap().unwrap();
    assert_eq!(observation.phase, Phase::Observe);
    a.complete(
        &observation,
        &Ok((
            json!({"arguments":{"action":"update","text":"Waiting for data"}}),
            vec![],
        )),
    )
    .unwrap();
    assert_eq!(a.events.last().unwrap().payload.text, "Waiting for data");
    assert_eq!(
        a.jobs[&observation.task.task_id].task.state,
        BotState::WaitingChildren
    );
}

#[test]
fn coordinator_can_steer_waiting_child_without_resending_assignment() {
    let (mut a, root, child) = delegate("bot:b");
    let claim = a.claim().unwrap().unwrap();
    a.complete(
        &claim,
        &Ok((
            json!({"arguments":{"action":"ask","text":"Need data"}}),
            vec![],
        )),
    )
    .unwrap();
    let observe = a.claim().unwrap().unwrap();
    a.complete(
        &observe,
        &Ok((
            json!({"arguments":{"action":"steer","task_id":child,"text":"use table B"}}),
            vec![],
        )),
    )
    .unwrap();
    assert_eq!(a.jobs[&root].task.state, BotState::WaitingChildren);
    assert_eq!(a.jobs[&child].task.state, BotState::Planning);
    assert!(a.jobs[&child].input.last().unwrap().contains("use table B"));
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.kind == BotKind::Delegate)
            .count(),
        1
    );
}

#[test]
fn cancellation_waits_for_receipt_and_survives_restart() {
    let (mut a, root, child) = delegate("acp:peer");
    let claim = a.claim().unwrap().unwrap();
    a.complete(&claim, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    a.cancel(&root);
    assert_eq!(a.jobs[&root].task.state, BotState::Cancelling);
    assert_eq!(a.jobs[&child].task.state, BotState::Cancelling);
    let pending = a.claim().unwrap().unwrap();
    a.complete(&pending, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    assert_eq!(a.jobs[&root].task.state, BotState::Cancelling);
    assert!(!a.events.iter().any(|e| e.kind == BotKind::Cancelled));
    let mut a: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    a.jobs.get_mut(&child).unwrap().due = 0;
    let checking = a.claim().unwrap().unwrap();
    assert_eq!(checking.phase, Phase::Bridge("poll".into()));
    a.complete(&checking, &Ok((json!({"status":"cancelled"}), vec![])))
        .unwrap();
    assert_eq!(a.jobs[&child].task.state, BotState::Cancelled);
    assert_eq!(a.jobs[&root].task.state, BotState::Cancelled);
}

#[test]
fn unconfirmed_cancellation_requires_reconciliation() {
    for status in ["unknown", "completed"] {
        let (mut a, root, child) = delegate("acp:peer");
        let claim = a.claim().unwrap().unwrap();
        a.complete(&claim, &Ok((json!({"status":"running"}), vec![])))
            .unwrap();
        a.cancel(&root);
        let pending = a.claim().unwrap().unwrap();
        a.complete(
            &pending,
            &Ok((json!({"status":status,"text":"inspect"}), vec![])),
        )
        .unwrap();
        assert_ne!(a.jobs[&child].task.state, BotState::Cancelled);
        assert_eq!(a.jobs[&root].task.state, BotState::Unknown);
        assert!(!a.events.iter().any(|e| e.kind == BotKind::Cancelled));
    }
}

#[test]
fn control_lane_stays_available_when_single_slot_is_full() {
    let (mut a, first) = setup();
    let mut second = Job::new(
        first.config.clone(),
        Value::Null,
        "bot:lead".into(),
        "progress?".into(),
    );
    let target = first.task.task_id.clone();
    a.save(first);
    let slow = a.claim().unwrap().unwrap();
    second.due = 0;
    a.save(second);
    let control = a.claim().unwrap().unwrap();
    a.complete(
        &control,
        &Ok((
            json!({"arguments":{"action":"status","task_id":target,"text":"still running"}}),
            vec![],
        )),
    )
    .unwrap();
    let task = &a.jobs[&control.task.task_id].task;
    assert_eq!(task.control, Some(true));
    assert_eq!(task.related_task_id.as_ref(), Some(&target));
    assert_eq!(a.jobs[&target].fence, slow.fence);
    assert!(a.events.last().unwrap().payload.deliverables.is_empty());
}

#[test]
fn peer_receipt_stream_observation_and_late_observer_are_separate() {
    let (mut a, root, child) = delegate("acp:peer");
    let first = a.claim().unwrap().unwrap();
    a.complete(
        &first,
        &Ok((json!({"status":"running","accepted":false}), vec![])),
    )
    .unwrap();
    assert!(!a.events.iter().any(|e| e.kind == BotKind::Accepted));
    let previous = a.events.last().unwrap().message_id.clone();
    a.events.clear();
    a.jobs.get_mut(&child).unwrap().due = 0;
    let poll = a.claim().unwrap().unwrap();
    a.complete(
        &poll,
        &Ok((json!({"status":"running","text":"partial"}), vec![])),
    )
    .unwrap();
    assert_eq!(a.events[0].kind, BotKind::Accepted);
    assert_eq!(a.events[0].reply_to.as_ref(), Some(&previous));
    assert_eq!(a.events[1].kind, BotKind::Progress);
    assert_eq!(a.events[1].visible, Some(false));
    let observer = a.claim().unwrap().unwrap();
    assert_eq!(observer.phase, Phase::Observe);
    a.jobs.get_mut(&child).unwrap().due = 0;
    // The reserved reply slot cannot block a poll at concurrency one.
    let poll = a.claim().unwrap().unwrap();
    a.complete(
        &poll,
        &Ok((json!({"status":"completed","text":"finished"}), vec![])),
    )
    .unwrap();
    assert_eq!(a.jobs[&root].task.state, BotState::Reviewing);
    assert_ne!(a.jobs[&root].fence, observer.fence);
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.kind == BotKind::Accepted)
            .count(),
        1
    );
    assert!(a.jobs[&root].input.last().unwrap().contains("finished"));
}

#[test]
fn agent_steering_preserves_the_request_and_advances_once() {
    let (mut a, root, child) = delegate("agent:peer");
    let launch = a.claim().unwrap().unwrap();
    a.complete(&launch, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    let mut owner = a.jobs.remove(&root).unwrap();
    a.append(&mut owner, "add formulas").unwrap();
    a.save(owner);
    let observe = a.claim().unwrap().unwrap();
    assert_eq!(observe.phase, Phase::Observe);
    a.complete(
        &observe,
        &Ok((
            json!({"arguments":{"action":"steer","task_id":child,"text":"add formulas"}}),
            vec![],
        )),
    )
    .unwrap();
    a.jobs.get_mut(&child).unwrap().due = 0;
    let poll = a.claim().unwrap().unwrap();
    a.complete(&poll, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    a.jobs.get_mut(&child).unwrap().due = 0;
    let steer = a.claim().unwrap().unwrap();
    assert_eq!(steer.phase, Phase::Bridge("steer".into()));
    assert_eq!(steer.followups, vec!["add formulas"]);
    a.complete(&steer, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    // A legacy adapter's live status is never a receipt for this supplement.
    assert_eq!(a.jobs[&child].followups, vec!["add formulas"]);
    assert_eq!(a.jobs[&child].task.requirements_revision, Some(0));
    assert_eq!(a.jobs[&child].phase, Phase::Bridge("poll".into()));
}

#[test]
fn pending_cancel_suppresses_optimistic_model_prose() {
    let (mut a, root, _) = delegate("agent:peer");
    let first = a.claim().unwrap().unwrap();
    a.complete(&first, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    let mut control = Job::new(
        a.bots["lead"].clone(),
        Value::Null,
        "bot:lead".into(),
        "Stop".into(),
    );
    a.decide(
        &mut control,
        json!({"arguments":{"action":"cancel","task_id":root,"text":"already stopped"}}),
        &[],
    )
    .unwrap();
    assert_eq!(control.task.control, Some(true));
    assert_eq!(a.jobs[&root].task.state, BotState::Cancelling);
    assert!(a
        .events
        .iter()
        .any(|e| e.kind == BotKind::Cancel && e.in_chat()));
    assert!(!a
        .events
        .iter()
        .any(|e| e.payload.text == "already stopped" || e.kind == BotKind::Cancelled));
}

#[test]
fn private_verified_answers_can_deliver_requested_file_or_page() {
    let (mut a, mut j) = setup();
    j.task.objective = "Create a report.md file with the answer".into();
    for direct in [false, true] {
        if direct {
            j.config.targets.clear();
        }
        let plan = a.prompt(&j, &[], "");
        let props = &plan["tool"]["parameters"]["properties"];
        assert_eq!(
            props["artifact"]["properties"]["kind"]["enum"],
            json!(["file", "page"])
        );
        assert_eq!(props.get("assignments").is_none(), direct);
    }
    let mut answer = json!({"arguments":{"action":"draft","text":"Saved the report",
        "artifact":{"title":"report.md","content":"# Report","kind":"file"}}});
    a.decide(&mut j, answer.clone(), &[]).unwrap();
    assert_eq!(j.phase, Phase::Review);
    assert!(a.additions.is_empty());
    answer["arguments"]["action"] = json!("answer");
    answer["arguments"]["verified"] = json!(true);
    answer["arguments"]["verification"] = json!("checked title and body");
    a.decide(&mut j, answer, &[]).unwrap();
    assert_eq!(a.additions.len(), 2);
    let material: BotMaterial = serde_json::from_str(&a.additions[0].body).unwrap();
    assert_eq!(material.title, "report.md");
    assert_eq!(material.content, "# Report");
    assert_eq!(material.source, format!("task:{}", j.task.task_id));
    assert_eq!(j.task.state, BotState::Completed);
}

#[test]
fn control_child_group_and_scheduled_responses_cannot_save_artifacts() {
    let (mut a, j) = setup();
    for variant in 0..4 {
        let mut j = j.clone();
        match variant {
            0 => j.task.control = Some(true),
            1 => j.depth = 1,
            2 => j.task.conversation_id = "room:r".into(),
            _ => j.task.routine_id = Some("daily".into()),
        }
        let contract = a.prompt(&j, &[], "");
        assert!(contract["tool"]["parameters"]["properties"]
            .get("artifact")
            .is_none());
        let answer = json!({"arguments":{"action":"answer","text":"Saved","verified":true,
            "verification":"checked", "artifact":{"title":"a","content":"b","kind":"page"}}});
        assert!(a.decide(&mut j, answer, &[]).is_err());
        assert!(a.additions.is_empty());
    }
}

#[test]
fn incomplete_delegation_requires_confirmation_before_another_paid_call() {
    let (mut a, j) = setup();
    let malformed = json!({"usage":12,"arguments":{"action":"delegate","text":"Starting"}});
    let id = j.task.task_id.clone();
    a.save(j);
    let claim = a.claim().unwrap().unwrap();
    a.complete(&claim, &Ok((malformed, vec![]))).unwrap();
    assert_eq!(a.jobs[&id].task.state, BotState::Failed);
    assert!(a.jobs[&id].input.last().unwrap().contains("assignments"));
    assert_eq!(a.jobs[&id].task.tokens, 12);
    assert!(a.jobs[&id]
        .audit
        .iter()
        .any(|e| e["action"] == "incomplete_delegation"));
    assert!(!a.events.iter().any(|e| e.kind == BotKind::Delegate));
    assert_eq!(a.jobs.len(), 1);
    assert!(a.claim().is_err());
}

#[test]
fn network_diagnostic_requires_a_trusted_failure_and_valid_id() {
    let reason = "SSRF_DENIED: code=ADDRESS; provider=sample; diag=NET-0123456789ABCDEF";
    let (mut a, mut model) = setup();
    a.decide(
        &mut model,
        json!({"arguments":{"action":"fail","text":reason}}),
        &[],
    )
    .unwrap();
    assert_eq!(model.task.failure.as_ref().unwrap().code, "DECISION_FAILED");
    for valid in [true, false] {
        let (mut a, j) = setup();
        let key = j.task.task_id.clone();
        a.save(j);
        let claim = a.claim().unwrap().unwrap();
        let detail = if valid {
            reason.to_owned()
        } else {
            format!("{reason} extra")
        };
        a.complete(&claim, &Err(detail)).unwrap();
        let f = a.jobs[&key].task.failure.as_ref().unwrap();
        assert_eq!(f.code, "SSRF_DENIED");
        assert_eq!(f.diagnostic_id == "NET-0123456789ABCDEF", valid);
    }
}

#[test]
fn empty_or_unaccepted_result_has_no_completion_evidence() {
    for reply in [
        json!({"status":"completed","text":" "}),
        json!({"status":"completed","text":"result","accepted":false}),
    ] {
        let (mut a, _, child) = delegate("acp:peer");
        let claim = a.claim().unwrap().unwrap();
        a.complete(&claim, &Ok((reply, vec![]))).unwrap();
        assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    }
}

fn waiting_peer(target: &str) -> (Account, String, String) {
    let (mut a, root, child) = delegate(target);
    let launch = a.claim().unwrap().unwrap();
    a.complete(
        &launch,
        &Ok((
            json!({"status":"waiting_approval","approval_id":"first","text":"Edit document"}),
            vec![],
        )),
    )
    .unwrap();
    let owner = a.claim().unwrap().unwrap();
    assert_eq!(owner.phase, Phase::Observe);
    a.complete(
        &owner,
        &Ok((json!({"arguments":{"action":"wait","text":""}}), vec![])),
    )
    .unwrap();
    (a, root, child)
}

#[test]
fn typed_approval_is_stable_even_when_titles_are_identical() {
    let (mut a, _, child) = delegate("agent:peer");
    let launch = a.claim().unwrap().unwrap();
    let reply = |kind| {
        Ok((
            json!({"status":"waiting_approval","approval_id":"first",
        "approval_kind":kind,"text":"ask_user\nApprove access?"}),
            vec![],
        ))
    };
    a.complete(&launch, &reply("peer")).unwrap();
    let j = a.jobs.get_mut(&child).unwrap();
    assert_eq!(
        j.task.approval.as_ref().unwrap().kind,
        BotApprovalKind::Peer
    );
    j.due = 0;
    let poll = a.claim().unwrap().unwrap();
    assert_eq!(poll.task.task_id, child);
    a.complete(&poll, &reply("question")).unwrap();
    assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    assert!(a.jobs[&child].task.approval.is_none());
}

#[test]
fn peer_approval_revision_survives_heartbeats_and_repeated_pushes_during_poll() {
    for target in ["agent:peer", "acp:peer"] {
        let (mut a, root, child) = waiting_peer(target);
        a.jobs.get_mut(&child).unwrap().due = 0;
        let poll = a.claim().unwrap().unwrap();
        let event = |payload| BotDomainEvent {
            event_id: id(),
            idempotency_key: id(),
            seq: 1,
            correlation_id: root.clone(),
            causation_id: None,
            conversation_id: poll.task.conversation_id.clone(),
            task_id: child.clone(),
            parent_task_id: Some(root.clone()),
            target: target.into(),
            source: poll.provider().into(),
            timestamp_ms: now(),
            payload,
        };
        let heartbeat = event(BotEventPayload::TaskHeartbeat {
            delegation_key: child.clone(),
            lease_until_ms: now() + 25_000,
            summary: poll.task.approval_text.clone(),
        });
        let approval = |text: &str| {
            event(BotEventPayload::TaskApprovalRequired {
                approval_id: "first".into(),
                text: text.into(),
                approval: poll.task.approval.clone(),
                changes: None,
            })
        };
        let notices = a.events.len();
        for push in [heartbeat, approval("Edit document")] {
            let cursor = a.seq;
            assert!(a.ingest_bridge_event(push.clone()));
            assert!(!a.ingest_bridge_event(push));
            let current = &a.jobs[&child];
            assert!(current.seq > cursor);
            assert!(current.has_recent_heartbeat(now()));
            assert_eq!(current.task.revision, poll.task.revision);
            assert_eq!(current.task.progress, poll.task.progress);
            assert_eq!(a.events.len(), notices);
            assert!(current.holds(&poll));
        }
        a.complete(
            &poll,
            &Ok((
                json!({"status":"waiting_approval","approval_id":"first","text":"Edit document"}),
                vec![],
            )),
        )
        .unwrap();
        assert_eq!(a.jobs[&child].task.revision, poll.task.revision);
        assert!(a.ingest_bridge_event(approval("Different question")));
        assert_ne!(a.jobs[&child].task.revision, poll.task.revision);
    }
}

#[test]
fn peer_approval_polls_once_per_interval_and_disconnect_wakes_owner_after_restart() {
    for target in ["acp:peer", "agent:peer"] {
        let (a, root, child) = waiting_peer(target);
        let mut a: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(a.next_due().is_some_and(|t| t > now()));
        assert!(a.claim().is_err());
        a.jobs.get_mut(&child).unwrap().due = 0;
        let check = a.claim().unwrap().unwrap();
        assert_eq!(check.phase, Phase::Bridge("poll".into()));
        assert_eq!(check.task.state, BotState::WaitingApproval);
        a.complete(
            &check,
            &Ok((
                json!({"status":"waiting_approval","approval_id":"first","text":"Edit document"}),
                vec![],
            )),
        )
        .unwrap();
        assert_eq!(a.jobs[&child].task.revision, check.task.revision);
        assert_eq!(
            a.events
                .iter()
                .filter(|e| e.kind == BotKind::Approval)
                .count(),
            1
        );
        assert_eq!(a.jobs[&root].phase, Phase::Idle);
        a.jobs.get_mut(&child).unwrap().due = 0;
        let check = a.claim().unwrap().unwrap();
        a.complete(
            &check,
            &Ok((json!({"status":"unknown","text":"Disconnected"}), vec![])),
        )
        .unwrap();
        assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
        assert!(a.jobs[&child].task.approval_id.is_none());
        assert_ne!(a.jobs[&root].phase, Phase::Idle);
    }
}

#[test]
fn peer_approval_deadline_does_not_depend_on_provider_or_execute_local_proposals() {
    let (mut a, _, child) = waiting_peer("acp:peer");
    let j = a.jobs.get_mut(&child).unwrap();
    j.task.changes = Some(vec![]);
    j.phase = Phase::Tool(json!({"tool":"write"}));
    j.due = 0;
    assert_eq!(a.next_due(), None);
    let j = a.jobs.get_mut(&child).unwrap();
    j.task.changes = None;
    j.phase = Phase::Idle;
    j.deadline = 0;
    assert!(a
        .claim_slot(false, false, |_, topic| topic.is_empty())
        .unwrap()
        .is_none());
    assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    assert!(a.jobs[&child].task.approval_id.is_none());
}

#[test]
fn peer_approval_poll_cannot_supersede_a_concurrent_decision() {
    let (mut a, _, child) = waiting_peer("acp:peer");
    a.jobs.get_mut(&child).unwrap().due = 0;
    let poll = a.claim().unwrap().unwrap();
    let j = a.jobs.get_mut(&child).unwrap();
    j.set(BotState::Running, Phase::Bridge("approve".into()));
    let approval = a.claim().unwrap().unwrap();
    assert_eq!(approval.phase, Phase::Bridge("approve".into()));
    assert_eq!(approval.task.approval_id.as_deref(), Some("first"));
    let mut stale: Account = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert!(stale
        .complete(&poll, &Ok((json!({"status":"unknown"}), vec![])))
        .is_err());
    a.complete(&approval, &Ok((json!({"status":"running"}), vec![])))
        .unwrap();
    assert!(a.jobs[&child].task.approval_id.is_none());
}

#[test]
fn peer_approval_survives_startup_but_not_loss_of_authority_or_mutated_content() {
    let (mut a, _, child) = waiting_peer("acp:peer");
    a.jobs.get_mut(&child).unwrap().due = 0;
    assert!(a
        .claim_slot(false, true, |_, topic| topic.is_empty())
        .is_err());
    assert!(a.claim_slot(false, false, |_, _| false).is_err());
    assert_eq!(a.jobs[&child].task.state, BotState::WaitingApproval);
    assert!(a
        .claim_slot(false, false, |_, topic| topic.is_empty())
        .unwrap()
        .is_none());
    assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    let (mut a, _, child) = waiting_peer("agent:peer");
    a.jobs.get_mut(&child).unwrap().due = 0;
    let check = a.claim().unwrap().unwrap();
    a.complete(
        &check,
        &Ok((
            json!({"status":"waiting_approval","approval_id":"first","text":"Different operation"}),
            vec![],
        )),
    )
    .unwrap();
    assert_eq!(a.jobs[&child].task.state, BotState::Unknown);
    assert!(a.jobs[&child].task.approval_id.is_none());
}

mod review;

mod context;
mod ownership;
mod privacy;

mod steer;
