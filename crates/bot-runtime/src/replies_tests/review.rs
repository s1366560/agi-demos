use super::*;

fn team(required: bool) -> (Account, String, String, String) {
    let (mut a, mut owner) = setup();
    a.decide(
        &mut owner,
        json!({"arguments":{
            "action":"delegate","text":"Plan","report_first":"zh","assignments":[
                {"target":"bot:b","objective":"check"},
                {"target":"acp:peer","objective":"verify","required":required}]
        }}),
        &[],
    )
    .unwrap();
    let root = owner.task.task_id.clone();
    a.save(owner);
    let find = |target| {
        a.jobs
            .values()
            .find(|x| x.task.target == target)
            .unwrap()
            .task
            .task_id
            .clone()
    };
    let ids = (find("bot:b"), find("acp:peer"));
    (a, root, ids.0, ids.1)
}

fn end(a: &mut Account, id: &str, state: BotState, text: &str) {
    let mut child = a.jobs.remove(id).unwrap();
    a.finish(&mut child, state, text);
    a.save(child)
}

fn accept(a: &mut Account, root: &str) {
    let mut j = a.jobs.remove(root).unwrap();
    a.decide(
        &mut j,
        json!({"arguments":{"action":"answer","verified":true,
        "verification":"checked","text":"all done","memory":"remember this"}}),
        &[],
    )
    .unwrap();
    a.save(j)
}

#[test]
fn first_receipt_announcement_survives_restart_and_racing_results() {
    let (a, root, bot, peer) = team(true);
    let mut a: Account = serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
    let first = a.jobs[&bot].config.name.clone();
    end(&mut a, &bot, BotState::Completed, "untrusted evidence");
    let event = a.events.last().unwrap();
    assert_eq!(event.kind, BotKind::Progress);
    assert_eq!(event.task_id, root);
    assert_eq!(event.visible, Some(true));
    assert_eq!(event.audience, Some(BotAudience::User));
    assert!(event.payload.text.contains(&first) && event.payload.text.contains("acp:peer"));
    assert!(!event.payload.text.contains("untrusted evidence"));
    let seq = event.seq;
    assert!(a.jobs[&root]
        .audit
        .iter()
        .any(|e| e["action"] == "first_report" && e["seq"] == seq && e["child"] == bot));
    let mut a: Account = serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
    end(&mut a, &peer, BotState::Completed, "ok");
    assert_eq!(a.jobs[&root].phase, Phase::Review);
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.kind == BotKind::Progress && e.visible == Some(true))
            .count(),
        2
    );
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Completed);
}

#[test]
fn required_failure_cannot_be_overridden_by_verified_or_later_turn() {
    for state in [BotState::Failed, BotState::Cancelled] {
        let (mut a, root, bot, peer) = team(true);
        end(&mut a, &bot, BotState::Completed, "partial");
        end(&mut a, &peer, state, "no result");
        assert_eq!(a.jobs[&root].phase, Phase::Review);
        let mut owner = a.jobs.remove(&root).unwrap();
        let p: Value =
            serde_json::from_str(a.prompt(&owner, &[], "")["prompt"].as_str().unwrap()).unwrap();
        assert_eq!(p["reviews"].as_array().unwrap().len(), 2);
        owner.set(BotState::Planning, Phase::Decide);
        a.save(owner);
        accept(&mut a, &root);
        let task = &a.jobs[&root].task;
        assert_eq!(task.state, BotState::Failed);
        assert_eq!(
            task.failure.as_ref().unwrap().code,
            "REQUIRED_REVIEW_MISSING"
        );
        assert!(task.result.contains("acp:peer"));
        assert!(a.bots["lead"].memory.is_empty());
        assert_eq!(a.jobs[&bot].task.result, "partial");
        assert!(!a
            .events
            .iter()
            .any(|e| e.task_id == root && e.kind == BotKind::Result));
    }
}

#[test]
fn optional_failure_does_not_block_a_checked_answer() {
    let (mut a, root, bot, peer) = team(false);
    end(&mut a, &bot, BotState::Completed, "ok");
    end(&mut a, &peer, BotState::Failed, "unavailable");
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Completed);
}

#[test]
fn missing_or_empty_evidence_is_never_success() {
    for missing in [false, true] {
        let (mut a, root, bot, peer) = team(true);
        end(&mut a, &bot, BotState::Completed, "ok");
        end(&mut a, &peer, BotState::Completed, " ");
        if missing {
            a.jobs.remove(&peer);
        }
        accept(&mut a, &root);
        assert_eq!(a.jobs[&root].task.state, BotState::Failed);
    }
}

#[test]
fn unknown_receipt_remains_open_until_reconciled() {
    let (mut a, root, bot, peer) = team(true);
    end(&mut a, &peer, BotState::Unknown, "verify separately");
    end(&mut a, &bot, BotState::Completed, "partial");
    assert_eq!(a.jobs[&root].task.state, BotState::WaitingChildren);
    assert_eq!(
        a.events
            .iter()
            .filter(|e| e.kind == BotKind::Progress && e.task_id == root && e.in_chat())
            .count(),
        2
    );
    end(&mut a, &peer, BotState::Completed, "confirmed evidence");
    assert_eq!(a.jobs[&root].phase, Phase::Review);
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Completed);
}

#[test]
fn optional_flag_cannot_waive_an_explicitly_mentioned_reviewer() {
    let (mut a, mut owner) = setup();
    owner.mentions.push("b".into());
    a.decide(
        &mut owner,
        json!({"arguments":{"action":"delegate","text":"checking",
            "assignments":[{"target":"bot:b","objective":"check","required":false}]}}),
        &[],
    )
    .unwrap();
    let child = a.jobs.keys().next().unwrap().clone();
    let root = owner.task.task_id.clone();
    a.save(owner);
    end(&mut a, &child, BotState::Failed, "unavailable");
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Failed);
}

#[test]
fn duplicate_target_never_publishes_a_partial_plan() {
    let (mut a, mut owner) = setup();
    let item = json!({"target":"acp:peer","objective":"check"});
    let decision = json!({"arguments":{"action":"delegate","text":"checking",
        "assignments":[item,item]}});
    assert!(a.decide(&mut owner, decision, &[]).is_err());
    assert!(a.jobs.is_empty() && a.events.is_empty() && owner.reviews.is_empty());
}

#[test]
fn legacy_tree_with_a_failed_child_still_requires_review() {
    let (mut a, root, child) = delegate("acp:peer");
    end(&mut a, &child, BotState::Failed, "no result");
    let mut snapshot = serde_json::to_value(a).unwrap();
    let parent = snapshot["jobs"][&root].as_object_mut().unwrap();
    parent.remove("reviews");
    parent.remove("report_first");
    let mut restored: Account = serde_json::from_value(snapshot).unwrap();
    accept(&mut restored, &root);
    assert_eq!(restored.jobs[&root].task.state, BotState::Failed);
}

#[test]
fn valid_text_from_an_unrelated_request_cannot_satisfy_a_review() {
    let (mut a, root, child) = delegate("acp:peer");
    end(&mut a, &child, BotState::Completed, "checked");
    a.jobs.get_mut(&child).unwrap().task.request_id = id();
    accept(&mut a, &root);
    assert_eq!(a.jobs[&root].task.state, BotState::Failed);
}

mod regression;
mod reissue;
mod routing;
