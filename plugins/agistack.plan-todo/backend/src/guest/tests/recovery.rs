use super::*;

#[tokio::test]
async fn guest_recovers_atomic_decision_without_delegating_or_replaying() {
    let host = Host::default();
    host.submit().await;
    assert_eq!(host.observe().await["status"], "pending_approval");
    assert_eq!(
        host.http("alice", "PUT", "mode", json!({"mode":"execute"}))
            .await
            .0,
        409
    );
    host.0
        .borrow_mut()
        .replies
        .extend(["offline", "not_found", "accepted", "completed"]);
    let (code, first) = host.decide("alice", true).await;
    assert_eq!(code, 200);
    assert_eq!(first["receipt"]["status"], "pending");
    assert_eq!(first["plan"]["status"], "approved");
    assert!(host.0.borrow().sends.is_empty());
    assert_eq!(host.observe().await, first["plan"]);
    assert_eq!(host.0.borrow().queries.len(), 1);
    assert_eq!(host.decide("bob", true).await.0, 403);
    assert_eq!(host.decide("alice", false).await.0, 409);
    host.0.borrow_mut().deny = true;
    assert_eq!(host.observe().await["receipt"]["retryable"], false);
    assert_eq!(host.decide("alice", true).await.0, 403);
    host.0.borrow_mut().deny = false;
    let (_, running) = host.decide("alice", true).await;
    assert_eq!(running["receipt"]["agent_status"], "accepted");
    assert_eq!(running["receipt"]["retryable"], true);
    assert!(!host.0.borrow().artifact);
    let (_, done) = host.decide("alice", true).await;
    assert_eq!(
        first["receipt"]["operation_id"],
        done["receipt"]["operation_id"]
    );
    assert_eq!(done["turn"]["reason"], "completed");
    assert_eq!(done["receipt"]["status"], "dispatched");
    assert_eq!(host.decide("alice", true).await.1, done);
    let s = host.0.borrow();
    assert_eq!(s.sends.len(), 1);
    assert_eq!(
        s.sends[0]["message"],
        "Plan approved. Proceed with executing the plan 'Release'."
    );
    assert!(s.writes[1]["value"]["outbox"]["operation_id"].is_string());
    assert!(s.writes[1]["retain"].as_bool().unwrap());
    assert_eq!(s.queries.len(), 3);
    assert!(!done.to_string().contains("alice"));
}

#[tokio::test]
async fn guest_queries_uncertain_send_and_never_invents_a_receipt() {
    let host = Host::default();
    host.submit().await;
    host.0
        .borrow_mut()
        .replies
        .extend(["not_found", "offline", "not_found", "completed"]);
    let (_, unknown) = host.decide("alice", false).await;
    assert_eq!(unknown["receipt"]["status"], "unknown");
    assert_eq!(
        host.decide("alice", false).await.1["receipt"]["status"],
        "unknown"
    );
    assert!(host.0.borrow().artifact);
    let (_, done) = host.decide("alice", false).await;
    assert_eq!(done["receipt"]["status"], "dispatched");
    assert_eq!(host.0.borrow().sends.len(), 1);
    assert_eq!(host.0.borrow().plans["mode"], "plan");
    host.0
        .borrow_mut()
        .plans
        .as_object_mut()
        .unwrap()
        .remove("outbox");
    assert_eq!(host.decide("alice", false).await.0, 409);
}

#[tokio::test]
async fn guest_preserves_todo_mode_and_policy_contracts_and_fails_closed() {
    let host = Host::default();
    let catalog = host
        .invoke("tools.catalog", json!({"tools":[]}))
        .await
        .unwrap();
    assert_eq!(catalog["payload"]["tools"].as_array().unwrap().len(), 3);
    host.invoke("plan.mode.set", json!({"mode":"plan"}))
        .await
        .unwrap();
    assert_eq!(
        host.invoke("plan.mode.get", json!({})).await.unwrap()["mode"],
        "plan"
    );
    let blocked = host
        .invoke("tools.pipeline", json!({"tool":"write"}))
        .await
        .unwrap();
    assert_eq!(blocked["result"]["decision"]["code"], "PLAN_MODE_ACTIVE");
    let reminders = host
        .invoke(
            "prompt.assemble",
            json!({"phase":"runtime_reminder","sections":[]}),
        )
        .await
        .unwrap();
    assert!(reminders["payload"]["sections"][0]
        .as_str()
        .unwrap()
        .contains("PLAN MODE"));
    let items = json!([{"id":"1","content":"ship","status":"pending"}]);
    host.invoke(
        "tools.invoke.todo_write",
        json!({"arguments":{"items":items}}),
    )
    .await
    .unwrap();
    assert_eq!(
        host.http("alice", "GET", "todos", Value::Null).await.1,
        items
    );
    host.0.borrow_mut().conflict = true;
    assert_eq!(
        host.http("alice", "PUT", "mode", json!({"mode":"execute"}))
            .await
            .0,
        409
    );
    assert_eq!(host.0.borrow().plans["mode"], "plan");
    host.0.borrow_mut().plans = json!({"session_id":"other","mode":"execute","updated_at_ms":1});
    assert_eq!(host.http("alice", "GET", "mode", Value::Null).await.0, 503);
    assert!(host
        .invoke("tools.pipeline", json!({"tool":"write"}))
        .await
        .is_err());
}

#[tokio::test]
async fn restored_pending_plan_is_read_only_even_if_legacy_mode_is_execute() {
    let host = Host::default();
    host.submit().await;
    host.0.borrow_mut().plans["mode"] = json!("execute");
    assert_eq!(
        host.invoke("plan.mode.get", json!({})).await.unwrap()["mode"],
        "plan"
    );
    let blocked = host
        .invoke("tools.pipeline", json!({"tool":"write","mutating":true}))
        .await
        .unwrap();
    assert_eq!(blocked["result"]["decision"]["kind"], "deny");
}

#[tokio::test]
async fn revocation_after_commit_prevents_a_new_agent_command() {
    let host = Host::default();
    host.submit().await;
    host.0.borrow_mut().revoke_at_commit = true;
    host.0.borrow_mut().replies.push_back("offline");
    assert_eq!(host.decide("alice", true).await.0, 403);
    assert!(host.0.borrow().queries.is_empty());
    assert_eq!(host.observe().await["receipt"]["retryable"], false);
}

#[tokio::test]
async fn lost_ack_write_reconciles_after_restart_without_a_second_send() {
    let host = Host::default();
    host.submit().await;
    host.0.borrow_mut().fail_ack = true;
    host.0
        .borrow_mut()
        .replies
        .extend(["not_found", "accepted"]);
    assert_eq!(host.decide("alice", true).await.0, 503);
    let saved = host.0.into_inner();
    assert!(saved.artifact);
    assert_eq!(saved.sends.len(), 1);
    let operation = saved.sends[0]["operation_id"].clone();
    let restarted = Host(RefCell::new(State {
        plans: saved.plans,
        revision: saved.revision,
        artifact: saved.artifact,
        replies: ["wrong_id", "completed"].into(),
        ..State::default()
    }));
    assert_eq!(restarted.observe().await["receipt"]["status"], "pending");
    assert_eq!(
        restarted.decide("alice", true).await.1["receipt"]["status"],
        "pending"
    );
    let (_, confirmed) = restarted.decide("alice", true).await;
    assert_eq!(confirmed["receipt"]["operation_id"], operation);
    assert_eq!(confirmed["receipt"]["agent_status"], "completed");
    assert!(!restarted.0.borrow().artifact);
    assert!(restarted.0.borrow().sends.is_empty());
}

#[tokio::test]
async fn concurrent_same_decision_observes_the_winner_and_feedback_stays_private() {
    let winner = Host::default();
    winner.submit().await;
    let request = json!({"approve":false,"version":1,"feedback":"private"});
    winner
        .0
        .borrow_mut()
        .replies
        .extend(["not_found", "failed"]);
    let (_, expected) = winner
        .http("alice", "POST", "plan/approve", request.clone())
        .await;
    assert_eq!(expected["receipt"]["retryable"], false);
    assert_eq!(expected["receipt"]["status"], "failed");
    assert_eq!(winner.0.borrow().sends.len(), 1);
    let viewer = winner.http("bob", "GET", "plan", Value::Null).await.1;
    assert!(viewer["receipt"].get("feedback").is_none());
    assert_eq!(winner.decide("alice", false).await.0, 409);
    let loser = Host::default();
    loser.submit().await;
    loser.0.borrow_mut().race = Some(winner.0.borrow().plans.clone());
    assert_eq!(
        loser.http("alice", "POST", "plan/approve", request).await,
        (200, expected)
    );
    assert_eq!(loser.decide("alice", true).await.0, 409);
    assert_eq!(loser.0.borrow().writes.len(), 1);
    assert!(loser.0.borrow().queries.is_empty());
    assert!(loser.0.borrow().sends.is_empty());
}

#[tokio::test]
async fn fast_agent_resubmission_keeps_the_rejected_receipt_and_the_new_pin() {
    let host = Host::default();
    host.submit().await;
    host.0.borrow_mut().replies.extend(["not_found", "revise"]);
    let (code, decision) = host.decide("alice", false).await;
    assert_eq!(code, 200);
    assert_eq!(decision["plan"]["version"], 2);
    assert_eq!(decision["receipt"]["approve"], false);
    assert_eq!(decision["receipt"]["agent_status"], "completed");
    let pending = host.observe().await;
    assert_eq!(pending["version"], 2);
    assert_eq!(pending["status"], "pending_approval");
    assert!(pending.get("receipt").is_none());
    assert!(host.0.borrow().artifact);
    assert_eq!(host.decide("alice", false).await.1, decision);
    assert_eq!(host.decide("alice", true).await.0, 409);
    assert_eq!(host.decide("bob", false).await.0, 403);
    assert_eq!(host.0.borrow().sends.len(), 1);
    host.0
        .borrow_mut()
        .replies
        .extend(["not_found", "completed"]);
    let (code, next) = host
        .http(
            "alice",
            "POST",
            "plan/approve",
            json!({"version":2,"approve":true}),
        )
        .await;
    assert_eq!(code, 200);
    assert_ne!(
        next["receipt"]["operation_id"],
        decision["receipt"]["operation_id"]
    );
    assert!(!host.0.borrow().artifact);
    assert_eq!(host.0.borrow().sends.len(), 2);
}

#[tokio::test]
async fn unrelated_turns_cannot_overwrite_uncertain_decisions() {
    for responses in [vec!["offline"], vec!["not_found", "offline"]] {
        let host = Host::default();
        host.submit().await;
        host.0.borrow_mut().replies.extend(responses);
        let (code, decision) = host.decide("alice", false).await;
        assert_eq!(code, 200);
        assert!(matches!(host.revise().await, Err(Failure(409, _))));
        host.0.borrow_mut().resume = Some("not-the-same-operation".into());
        assert!(matches!(host.revise().await, Err(Failure(409, _))));
        assert_eq!(host.observe().await, decision["plan"]);
        assert!(host.0.borrow().artifact);
    }
}

#[tokio::test]
async fn only_a_verified_inbox_record_releases_an_unknown_delivery() {
    let host = Host::default();
    host.submit().await;
    host.0.borrow_mut().replies.extend([
        "not_found",
        "offline",
        "unknown",
        "not_found",
        "completed",
    ]);
    let (code, lost) = host.decide("alice", true).await;
    assert_eq!(code, 200);
    let id = &lost["receipt"]["operation_id"];
    assert_eq!(lost["receipt"]["status"], "unknown");
    assert!(host.0.borrow().artifact);
    let (_, verified) = host.decide("alice", true).await;
    assert_eq!(verified["receipt"]["status"], "unknown");
    assert_eq!(verified["receipt"]["agent_status"], "unknown");
    assert_eq!(verified["receipt"]["operation_id"], *id);
    assert!(!host.0.borrow().artifact);
    assert!(lost["receipt"].get("agent_status").is_none());
    assert_eq!(host.decide("alice", true).await.1, verified);
    let (_, done) = host.decide("alice", true).await;
    assert_eq!(done["receipt"]["operation_id"], *id);
    assert_eq!(done["receipt"]["agent_status"], "completed");
    assert_eq!(host.0.borrow().sends.len(), 1);
}

#[tokio::test]
async fn unsupported_query_reply_cannot_dispatch_or_acknowledge_the_decision() {
    let host = Host::default();
    host.submit().await;
    host.0
        .borrow_mut()
        .replies
        .extend(["bad_status", "not_found", "completed"]);
    let (_, first) = host.decide("alice", true).await;
    assert_eq!(first["receipt"]["status"], "pending");
    assert!(host.0.borrow().artifact);
    assert!(host.0.borrow().sends.is_empty());
    let (_, confirmed) = host.decide("alice", true).await;
    assert_eq!(
        confirmed["receipt"]["operation_id"],
        first["receipt"]["operation_id"]
    );
    assert_eq!(confirmed["receipt"]["agent_status"], "completed");
    assert_eq!(host.0.borrow().sends.len(), 1);
}
