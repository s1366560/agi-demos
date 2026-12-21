//! No Agent imports. Only the public, owner-bound command/event protocol crosses here.
mod approvals;
use super::*;

pub(super) const PROVIDER: &str = "agistack.agent-runtime";
const TARGETS: &str = "agent.command.targets";
const OPEN: &str = "agent.command.open_private";
const EVENTS: &str = "agent.session.events";
const SEND: &str = "agent.command.send_message";
pub(super) const STEER: &str = "agent.command.steer_private";
const APPROVE: &str = "agent.command.resolve_approval";
const CANCEL: &str = "agent.command.cancel";
pub const TOPICS: [&str; 7] = [TARGETS, OPEN, EVENTS, SEND, STEER, APPROVE, CANCEL];

pub(super) async fn targets(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    resolve: Option<&str>,
) -> Vec<String> {
    let payload = resolve.map_or_else(|| json!({}), |target| json!({"resolve": target}));
    host.events_request_to(p, PROVIDER, TARGETS, payload)
        .await
        .ok()
        .and_then(|v| serde_json::from_value(v["targets"].clone()).ok())
        .unwrap_or_default()
}

async fn policy(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    op: &str,
    input: Value,
) -> RuntimeResult<Value> {
    if host.has_stream_policy() {
        host.stream_policy(p, op, input).await
    } else {
        crate::policy::process(op, input).map_err(error)
    }
}

fn result(status: &str, reason: &str, text: &str) -> Value {
    match status {
        "completed" if reason == "completed" && !text.trim().is_empty() => {
            update("completed", text)
        }
        "cancelled" if reason == "aborted" => update("cancelled", text),
        "failed" if reason != "completed" => {
            update("failed", if text.is_empty() { reason } else { text })
        }
        _ => update(
            "unknown",
            "The result is uncertain. Check the outcome before retrying.",
        ),
    }
}

// A terminal event belongs to the original private session. An incomplete
// history is never a reason to send a replacement turn.
fn replay(events: &[Value]) -> Value {
    let mut answer = String::new();
    let mut end = "";
    let mut interrupted = false;
    let mut pause = None;
    for event in events {
        let payload = &event["payload"];
        match payload["type"].as_str() {
            Some("turn_start" | "user_message") => {
                answer.clear();
                end = "";
                interrupted = false;
                pause = None;
            }
            Some("plugin_custom")
                if payload["data"]["plugin_id"] == "agistack.agent-runtime"
                    && payload["data"]["event_type"] == "supervisor.review.v1" =>
            {
                pause = match payload["data"]["payload"]["decision"].as_str() {
                    Some("paused") => Some("LOOP_PAUSED"),
                    Some("unavailable") => Some("SUPERVISOR_UNAVAILABLE"),
                    _ => None,
                }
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
    if end == "awaiting_human" {
        return agistack_bot_bridge::intervention(pause, false);
    }
    if interrupted && end == "completed" {
        return update(
            "unknown",
            "The Agent response was interrupted. Verify the outcome.",
        );
    }
    let status = crate::policy::process(
        "bridge.finish",
        json!({"reason":end,"has_text":!answer.trim().is_empty()}),
    )
    .unwrap_or(Value::Null);
    result(status.as_str().unwrap_or_default(), end, &answer)
}

// A private session is stable across adapter restarts. A terminal answer
// belongs only to the run pinned by the original user input.
fn replay_for_run(events: &[Value], run_id: Option<&str>) -> Value {
    let Some(run) = run_id else {
        return replay(events);
    };
    let mut matched = false;
    for (seq, event) in events.iter().enumerate() {
        if event["seq"].as_u64() != Some(seq as u64) {
            return update("unknown", "Incomplete private Agent history");
        }
        let payload = &event["payload"];
        let data = &payload["data"];
        if payload["type"] == "inbox_spliced" && data["target"] == "next_turn" {
            for input in data["inserted"].as_array().into_iter().flatten() {
                if input["source"]["kind"] == "user" {
                    if matched || input["message_id"] != run {
                        return update("unknown", "Private Agent run mismatch");
                    }
                    matched = true;
                }
            }
        }
    }
    if !matched {
        return update("unknown", "Private Agent run not confirmed");
    }
    replay(events)
}

pub(super) async fn recover(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    sid: &str,
    run_id: Option<&str>,
) -> Value {
    match host
        .events_request_to(
            p,
            PROVIDER,
            EVENTS,
            json!({"private":true,"session_id":sid}),
        )
        .await
    {
        Ok(snapshot) if run_id.is_none() || snapshot["session_id"] == sid => replay_for_run(
            snapshot["events"].as_array().map_or(&[], Vec::as_slice),
            run_id,
        ),
        Ok(_) => update("unknown", "Private Agent session mismatch"),
        Err(_) => update("unknown", "Agent history unavailable"),
    }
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
    if let Ok(answer) = tokio::time::timeout(
        Duration::from_millis(350),
        recover(&host, &principal, &sid, req.run_id.as_deref()),
    )
    .await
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
    if !targets(host, p, Some(&req.target))
        .await
        .contains(&req.target)
    {
        return update("failed", "Agent or selected preset unavailable");
    }
    let mut open = json!({"session_id":sid});
    if let Some(selection) = &req.workspace_binding {
        open["workspace_binding"] = selection.clone();
    }
    let opened = host.events_request_to(p, PROVIDER, OPEN, open).await;
    if !opened
        .is_ok_and(|reply| req.workspace_binding.is_none() || reply["workspace_bound"] == true)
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
    if req.run_id.is_some() && snapshot["session_id"] != sid {
        return update("unknown", "Private Agent session mismatch");
    }
    if !events.is_empty() {
        return replay_for_run(events, req.run_id.as_deref());
    }
    // The journal must stop claiming "reserved, no effects" before
    // crossing the private event boundary, including on a process crash.
    if let Some(receipts) = &worker.receipts {
        if receipts.session(sid).await.is_err() {
            return update("unknown", "Unable to confirm private Agent reservation");
        }
    }
    if *worker.stop.borrow()
        || worker
            .until
            .is_some_and(|at| at <= tokio::time::Instant::now())
    {
        return update("cancelled", "Stopped before launch");
    }
    let preset = req
        .target
        .strip_prefix("agent:")
        .filter(|p| *p != "default");
    let Ok(command) = policy(
        host,
        p,
        "bridge.prepare",
        json!({"target":req.target,"message":req.message}),
    )
    .await
    else {
        return update("failed", "Agent delegation policy unavailable");
    };
    let Some(message) = command["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty() && m.len() <= MAX_BYTES)
    else {
        return update("failed", "Agent delegation message unavailable");
    };
    if command["preset_id"] != json!(preset) {
        return update("failed", "Agent delegation target mismatch");
    }
    let mut payload = json!({"private":true,"session_id":sid,"message":message,"preset_id":preset,
            "run_id":req.run_id});
    let mut topic = SEND;
    let mut pump = approvals::Pump::new(host, p, sid, &mut worker);
    loop {
        if !pump.authorized() {
            return update("unknown", "Agent delegation unavailable");
        }
        // Modern Harness turns wait inside the send call until an inline
        // approval is resolved. Preserve that future as the sole result.
        let dispatch = host.events_request_to(p, PROVIDER, topic, payload);
        let reply = tokio::select! {
            biased;
            result = dispatch => result,
            error = pump.watch_inline() => {
                let cancel = host.events_request_to(
                    p, PROVIDER, CANCEL, json!({"private":true,"session_id":sid})
                );
                let _ = tokio::time::timeout(Duration::from_millis(500), cancel).await;
                return error;
            }
        };
        let Ok(reply) = reply else {
            return recover(host, p, sid, req.run_id.as_deref()).await;
        };
        let reason = reply["reason"].as_str().unwrap_or("");
        if reason != "awaiting_human" {
            let text = reply["final_text"].as_str().unwrap_or_default();
            let status = policy(
                host,
                p,
                "bridge.finish",
                json!({
                    "reason":reason,"has_text":!text.trim().is_empty()
                }),
            )
            .await
            .unwrap_or(Value::Null);
            return result(status.as_str().unwrap_or_default(), reason, text);
        }
        if let Some(code @ ("SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED")) =
            reply["pause_code"].as_str()
        {
            return agistack_bot_bridge::intervention(Some(code), false);
        }
        // Older providers instead end the turn and require a second request
        // to resume it. Do not send a new user message for either protocol.
        topic = APPROVE;
        payload = match pump.detached().await {
            Ok(payload) => payload,
            Err(error) => return error,
        };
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

#[test]
fn private_recovery_requires_the_original_run_and_contiguous_events() {
    let mut events = vec![
        json!({"seq":0,"payload":{"type":"inbox_spliced","data":{"target":"next_turn","inserted":[{"source":{"kind":"user"},"message_id":"run-a"}]}}}),
        json!({"seq":1,"payload":{"type":"assistant_message","data":{"content":[{"kind":"text","text":"finished"}]}}}),
        json!({"seq":2,"payload":{"type":"turn_end","data":{"reason":"completed"}}}),
    ];
    assert_eq!(replay_for_run(&events, Some("run-b"))["status"], "unknown");
    assert_eq!(
        replay_for_run(&events, Some("run-a"))["status"],
        "completed"
    );
    events[2]["seq"] = json!(4);
    assert_eq!(replay_for_run(&events, Some("run-a"))["status"], "unknown");
}
