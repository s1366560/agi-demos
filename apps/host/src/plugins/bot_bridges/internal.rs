//! No Agent imports. Only the public, owner-bound command/event protocol crosses here.
use super::*;

pub(super) const PROVIDER: &str = "agistack.agent-runtime";
const TARGETS: &str = "agent.command.targets";
const OPEN: &str = "agent.command.open_private";
const EVENTS: &str = "agent.session.events";
const SEND: &str = "agent.command.send_message";
pub(super) const STEER: &str = "agent.command.steer_private";
const APPROVE: &str = "agent.command.resolve_approval";
const CANCEL: &str = "agent.command.cancel";
pub(super) const TOPICS: [&str; 7] = [TARGETS, OPEN, EVENTS, SEND, STEER, APPROVE, CANCEL];

pub(super) async fn targets(host: &ScopedHostApi, p: &PrincipalContext) -> Vec<String> {
    host.events_request_to(p, PROVIDER, TARGETS, json!({}))
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v["targets"].clone()).ok())
        .unwrap_or_default()
}

fn result(reason: &str, text: &str) -> Value {
    match reason {
        "completed" if !text.trim().is_empty() => update("completed", text),
        "aborted" => update("cancelled", text),
        "error" | "refusal" | "max_steps" => {
            update("failed", if text.is_empty() { reason } else { text })
        }
        _ => update(
            "unknown",
            "The result is uncertain. Check the outcome before retrying.",
        ),
    }
}

fn replay(events: &[Value]) -> Value {
    let mut answer = String::new();
    let mut end = "";
    let mut interrupted = false;
    for event in events {
        let payload = &event["payload"];
        match payload["type"].as_str() {
            Some("turn_start" | "user_message") => {
                answer.clear();
                end = "";
                interrupted = false;
            }
            Some("assistant_attempt") => interrupted = true,
            Some("assistant_message") => {
                interrupted = payload["data"]["interrupted"] == true;
                answer = payload["data"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["kind"] == "text")
                    .filter_map(|item| item["text"].as_str())
                    .collect();
            }
            Some("turn_end") => end = payload["data"]["reason"].as_str().unwrap_or(""),
            _ => {}
        }
    }
    if interrupted && end == "completed" {
        return update(
            "unknown",
            "The Agent response was interrupted. Verify the outcome.",
        );
    }
    result(end, &answer)
}

pub(super) async fn recover(host: &ScopedHostApi, p: &PrincipalContext, sid: &str) -> Value {
    match host
        .events_request_to(
            p,
            PROVIDER,
            EVENTS,
            json!({"private":true,"session_id":sid}),
        )
        .await
    {
        Ok(snapshot) => replay(snapshot["events"].as_array().map_or(&[], Vec::as_slice)),
        Err(_) => update("unknown", "Agent history unavailable"),
    }
}

/// The harness has distinct typed question and permission records. A bare
/// call ID (projection fallback) cannot authorize an operation.
pub(super) fn question(kind: &Value, tool: &Value) -> Option<bool> {
    match (kind.as_str()?, tool.as_str()?.trim()) {
        ("ask_user", "ask_user") => Some(true),
        ("tool_approval" | "approval", name) if !name.is_empty() && name != "ask_user" => {
            Some(false)
        }
        _ => None,
    }
}

#[test]
fn unknown_approval_kinds_never_grant_permission() {
    for kind in [Value::Null, json!("future_kind"), json!("ask_user")] {
        assert_eq!(question(&kind, &json!("edit")), None);
    }
    assert_eq!(question(&json!("tool_approval"), &json!("ask_user")), None);
    assert_eq!(question(&json!("ask_user"), &json!("ask_user")), Some(true));
    assert_eq!(
        question(&json!("approval"), &json!("workflow_approval_gate")),
        Some(false)
    );
}

pub(super) async fn drive(
    host: ScopedHostApi,
    principal: PrincipalContext,
    req: Request,
    worker: Worker,
) -> Value {
    let sid = req.key(&principal);
    let mut stop = worker.stop.clone();
    let until = worker.until;
    if *stop.borrow() {
        return update("cancelled", "Cancelled before launch");
    }
    let run = run_turn(&host, &principal, &req, &sid, worker);
    tokio::pin!(run);
    let cancelled = tokio::select! {
        biased;
        _ = stop.changed() => true,
        _ = async {
            match until {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        } => false,
        answer = &mut run => return answer,
    };
    // Let the Agent close its turn and synthesize interrupted tool results.
    let cancellation = host.events_request_to(
        &principal,
        PROVIDER,
        CANCEL,
        json!({"private":true,"session_id":sid}),
    );
    let running = tokio::time::timeout(Duration::from_millis(500), cancellation).await;
    if matches!(running,Ok(Ok(ref v)) if v["cancelled"]==true) {
        if let Ok(answer) = tokio::time::timeout(Duration::from_millis(800), &mut run).await {
            return answer;
        }
    }
    // A set cancellation flag is not a terminal event. Recover the durable
    // turn if it raced our stop, otherwise require explicit reconciliation.
    if let Ok(answer) =
        tokio::time::timeout(Duration::from_millis(350), recover(&host, &principal, &sid)).await
    {
        if answer["status"] != "unknown" {
            return answer;
        }
    }
    let detail = if cancelled {
        "The Agent did not confirm cancellation. Verify the outcome."
    } else {
        "The Agent timed out. Check the outcome before retrying."
    };
    update("unknown", detail)
}

async fn run_turn(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    req: &Request,
    sid: &str,
    mut worker: Worker,
) -> Value {
    if !targets(host, p).await.contains(&req.target) {
        return update("failed", "Agent or selected preset unavailable");
    }
    if host
        .events_request_to(p, PROVIDER, OPEN, json!({"session_id":sid}))
        .await
        .is_err()
    {
        return update("failed", "Private Agent session unavailable");
    }
    let snapshot = host
        .events_request_to(
            p,
            PROVIDER,
            EVENTS,
            json!({"private":true,"session_id":sid}),
        )
        .await;
    let Some(snapshot) = snapshot.ok() else {
        return update("unknown", "Agent history unavailable");
    };
    let Some(events) = snapshot["events"].as_array() else {
        return update("unknown", "Invalid Agent history");
    };
    if !events.is_empty() {
        return replay(events);
    }
    let preset = req
        .target
        .strip_prefix("agent:")
        .filter(|p| *p != "default");
    let mut payload = json!({"private":true,"session_id":sid,"message":req.message,"preset_id":preset,
            "run_id":req.run_id});
    let mut topic = SEND;
    let mut reviewed = std::collections::BTreeSet::new();
    loop {
        let reply = host.events_request_to(p, PROVIDER, topic, payload).await;
        let Ok(reply) = reply else {
            return recover(host, p, sid).await;
        };
        let reason = reply["reason"].as_str().unwrap_or("");
        if reason != "awaiting_human" {
            return result(reason, reply["final_text"].as_str().unwrap_or(""));
        }
        let Ok(snapshot) = host
            .events_request_to(
                p,
                PROVIDER,
                EVENTS,
                json!({"private":true,"session_id":sid}),
            )
            .await
        else {
            return update("unknown", "Agent approval unavailable");
        };
        let pending = &snapshot["pending_approvals"][0];
        let Some(question) = question(&pending["kind"], &pending["tool_name"]) else {
            return update("unknown", "Agent approval type unavailable");
        };
        let Some(call_id) = pending["call_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
        else {
            return update("unknown", "Agent approval has expired");
        };
        if !reviewed.insert(Sha256::digest(call_id)) {
            return update("unknown", "Agent repeated a resolved approval");
        }
        let id = Uuid::new_v4().to_string();
        let details = format!(
            "{}\n{}\n{}",
            pending["tool_name"].as_str().unwrap_or_default(),
            pending["reason"].as_str().unwrap_or_default(),
            pending["raw_arguments"].as_str().unwrap_or_default()
        );
        if details.len() > MAX_BYTES {
            return update("failed", "Approval details exceed limit");
        }
        worker
            .progress
            .send_replace(approval(&id, &details, question));
        let Some(Control::Approve {
            id: actual,
            approved,
            text,
        }) = worker.commands.recv().await
        else {
            return update("unknown", "No approval received");
        };
        if actual != id {
            return update("unknown", "Approval ID mismatch");
        }
        let decision = approval_action(approved, question, &text);
        topic = APPROVE;
        payload = json!({"private":true,"session_id":sid,"call_id":call_id,"decision":decision,"text":text});
    }
}

#[cfg(test)]
#[test]
fn replay_requires_a_terminal_event_for_the_latest_turn() {
    let mut log = vec![
        json!({"payload":{"type":"assistant_message","data":{"content":[{"kind":"text","text":"ok"}]}}}),
    ];
    assert_eq!(replay(&log)["status"], "unknown");
    log.push(json!({"payload":{"type":"turn_end","data":{"reason":"completed"}}}));
    assert_eq!(replay(&log)["text"], "ok");
    log[0]["payload"]["data"]["interrupted"] = json!(true);
    assert_eq!(replay(&log)["status"], "unknown");
    log.push(json!({"payload":{"type":"turn_start","data":{}}}));
    assert_eq!(replay(&log)["status"], "unknown");
}
