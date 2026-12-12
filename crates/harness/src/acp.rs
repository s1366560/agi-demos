//! Streaming Agent Client Protocol (ACP) JSON-RPC 2.0 host (`--profile acp`)
//! compatible with Zed, JetBrains, and VS Code ACP clients over NDJSON stdio.
//!
//! Supported methods:
//! - `initialize`
//! - `session/new`
//! - `session/load`
//! - `session/set_mode`
//! - `session/prompt` (concurrently streams `session/update` notifications)
//! - `session/cancel` (non-blocking live cancellation of active turn)
//! - `session/resolve_approval` (inline HITL approval resolution)

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_core::agent::projections::AssistantStreamFrame;
use agistack_core::agent::session::{CompactStreamFrame, ContentBlock, SessionEventPayload};
use agistack_runtime::{EventEnvelope, PrincipalContext};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::event_contracts::{TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET};
use crate::guards::{ApprovalDecision, PendingApproval};
use crate::plan_todo::{ExecutionMode, PlanDocument, PlanService};
use crate::runtime_types::HarnessEvent;
use crate::session_actor::HarnessRuntime;

/// Run the streaming ACP server over standard input and standard output.
pub async fn run_acp_stdio(harness: &Arc<HarnessRuntime>) -> std::io::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_acp_io(harness, stdin, stdout).await
}

/// Run the streaming ACP JSON-RPC 2.0 loop over arbitrary async streams
/// (used directly by `--profile acp` and end-to-end snapshot tests).
pub async fn run_acp_io<R, W>(
    harness: &Arc<HarnessRuntime>,
    mut reader: R,
    mut writer: W,
) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    // Standalone fallback used strictly when no `HostEventBus` / `agistack.plan-todo`
    // handler is mounted on `HarnessRuntime` (e.g. minimal unit/snapshot harnesses).
    let fallback_plans = PlanService::new();

    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.write_all(b"\n").await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = req
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = req.get("id").cloned();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        match method.as_str() {
            "initialize" => {
                if let Some(id) = id {
                    send_json(
                        &out_tx,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": 1,
                                "agentInfo": {
                                    "name": "agistack-host",
                                    "version": env!("CARGO_PKG_VERSION")
                                },
                                "agentCapabilities": {
                                    "loadSession": true,
                                    "streamingUpdates": true,
                                    "promptCancellation": true,
                                    "modes": ["execute", "plan"]
                                }
                            }
                        }),
                    );
                }
            }
            "session/new" => {
                let sid = params
                    .get("sessionId")
                    .or_else(|| params.get("session_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!("acp-{}", &Uuid::new_v4().simple().to_string()[..10])
                    });
                let mode = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(ExecutionMode::parse)
                    .unwrap_or(ExecutionMode::Execute);
                let _ = harness
                    .create_session_header_if_absent_for_tenant(&sid, "default", None, None, None)
                    .await;
                let resolved_mode = acp_set_mode(harness, &fallback_plans, &sid, mode)
                    .await
                    .unwrap_or(mode);
                if let Some(id) = id {
                    send_json(
                        &out_tx,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": sid,
                                "mode": resolved_mode.as_str(),
                                "availableModes": ["execute", "plan"]
                            }
                        }),
                    );
                }
            }
            "session/load" => {
                let sid = extract_session_id(&params);
                match harness.load_session(&sid).await {
                    Ok(log) => {
                        for ev in log.iter_events() {
                            if let Some(update) = session_event_to_acp_update(&ev.payload) {
                                send_update(&out_tx, &sid, update);
                            }
                        }
                        let event_count = log.iter_events().count();
                        let mode = acp_get_mode(harness, &fallback_plans, &sid).await;
                        if let Some(id) = id {
                            send_json(
                                &out_tx,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "sessionId": sid,
                                        "eventCount": event_count,
                                        "mode": mode.as_str(),
                                    }
                                }),
                            );
                        }
                    }
                    Err(err) => {
                        if let Some(id) = id {
                            send_error(&out_tx, id, -32000, &err.to_string());
                        }
                    }
                }
            }
            "session/set_mode" => {
                let sid = extract_session_id(&params);
                let mode_str = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("execute");
                if let Some(mode) = ExecutionMode::parse(mode_str) {
                    match acp_set_mode(harness, &fallback_plans, &sid, mode).await {
                        Ok(resolved) => {
                            if let Some(id) = id {
                                send_json(
                                    &out_tx,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "sessionId": sid, "mode": resolved.as_str() }
                                    }),
                                );
                            }
                        }
                        Err(err) => {
                            if let Some(id) = id {
                                send_error(&out_tx, id, -32000, &err);
                            }
                        }
                    }
                } else if let Some(id) = id {
                    send_error(
                        &out_tx,
                        id,
                        -32602,
                        "invalid mode (expected execute or plan)",
                    );
                }
            }
            "session/cancel" => {
                let sid = extract_session_id(&params);
                let cancelled = harness.cancel_session(&sid).await;
                if let Some(id) = id {
                    send_json(
                        &out_tx,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "sessionId": sid, "cancelled": cancelled }
                        }),
                    );
                }
            }
            "session/resolve_approval" => {
                let sid = extract_session_id(&params);
                let call_id = params
                    .get("callId")
                    .or_else(|| params.get("call_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let decision_raw = params
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("deny");
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let decision = match decision_raw {
                    "approve_once" => ApprovalDecision::ApproveOnce,
                    "approve_session" => ApprovalDecision::ApproveSession,
                    "answer" | "respond" => ApprovalDecision::Answer {
                        text: text.unwrap_or_default(),
                    },
                    _ => ApprovalDecision::Deny {
                        reason: text.unwrap_or_else(|| "denied via ACP".into()),
                    },
                };
                let h = Arc::clone(harness);
                let tx = out_tx.clone();
                tokio::spawn(async move {
                    match h.resolve_approval(&sid, &call_id, decision).await {
                        Ok(res) => {
                            if let Some(id) = id {
                                send_json(
                                    &tx,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "stopReason": format!("{:?}", res.reason).to_lowercase(),
                                            "turn": res.turn,
                                            "text": res.final_text,
                                        }
                                    }),
                                );
                            }
                        }
                        Err(err) => {
                            if let Some(id) = id {
                                send_error(&tx, id, -32000, &err.to_string());
                            }
                        }
                    }
                });
            }
            "session/prompt" => {
                let sid = extract_session_id(&params);
                let prompt = extract_prompt_text(&params);
                let preset = params
                    .get("preset")
                    .and_then(Value::as_str)
                    .map(str::to_string);

                let h = Arc::clone(harness);
                let plans_bg = fallback_plans.clone();
                let tx = out_tx.clone();
                let mut rx = h.subscribe();

                // Spawn prompt execution concurrently so `session/cancel` and
                // `session/resolve_approval` can arrive live while the turn runs or suspends!
                tokio::spawn(async move {
                    let h_stream = Arc::clone(&h);
                    let tx_stream = tx.clone();
                    let sid_stream = sid.clone();
                    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();

                    let forwarder = tokio::spawn(async move {
                        let mut emitted_approvals = BTreeSet::<String>::new();
                        loop {
                            tokio::select! {
                                _ = &mut stop_rx => {
                                    while let Ok(ev) = rx.try_recv() {
                                        emit_acp_event(
                                            &h_stream,
                                            &tx_stream,
                                            &sid_stream,
                                            ev,
                                            &mut emitted_approvals,
                                        );
                                    }
                                    break;
                                }
                                msg = rx.recv() => {
                                    match msg {
                                        Ok(ev) => {
                                            emit_acp_event(
                                                &h_stream,
                                                &tx_stream,
                                                &sid_stream,
                                                ev,
                                                &mut emitted_approvals,
                                            );
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                            tracing::warn!(
                                                session_id = %sid_stream,
                                                skipped = skipped,
                                                "ACP event stream lagged; syncing pending approvals"
                                            );
                                            emit_unemitted_pending_approvals(
                                                &h_stream,
                                                &tx_stream,
                                                &sid_stream,
                                                &mut emitted_approvals,
                                            );
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                    }
                                }
                            }
                        }
                        emitted_approvals
                    });

                    let result = h.send_message(&sid, &prompt, preset.as_deref()).await;
                    let _ = stop_tx.send(());
                    let emitted = forwarder.await.unwrap_or_default();

                    if let Some(plan) = acp_get_plan(&h, &plans_bg, &sid).await {
                        send_update(
                            &tx,
                            &sid,
                            json!({
                                "sessionUpdate": "plan",
                                "title": plan.title,
                                "status": plan.status.as_str(),
                                "version": plan.version,
                                "content": plan.content_markdown,
                            }),
                        );
                    }
                    for pending in h.list_pending_approvals(&sid) {
                        if !emitted.contains(&pending.call_id) {
                            send_update(&tx, &sid, pending_approval_to_update(&pending));
                        }
                    }

                    if let Some(id) = id {
                        match result {
                            Ok(res) => send_json(
                                &tx,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "sessionId": sid,
                                        "stopReason": format!("{:?}", res.reason).to_lowercase(),
                                        "turn": res.turn,
                                        "steps_executed": res.steps_executed,
                                        "text": res.final_text,
                                    }
                                }),
                            ),
                            Err(err) => send_error(&tx, id, -32000, &err.to_string()),
                        }
                    }
                });
            }
            other => {
                if let Some(id) = id {
                    send_error(&out_tx, id, -32601, &format!("unknown ACP method: {other}"));
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn acp_set_mode(
    harness: &HarnessRuntime,
    fallback: &PlanService,
    session_id: &str,
    mode: ExecutionMode,
) -> Result<ExecutionMode, String> {
    if let Some(bus) = harness
        .event_bus()
        .filter(|b| b.has_handler(TOPIC_PLAN_MODE_SET))
    {
        let principal = PrincipalContext::system();
        let resp = bus
            .request(EventEnvelope::new(
                TOPIC_PLAN_MODE_SET,
                "agistack.agent-runtime",
                &principal,
                json!({
                    "session_id": session_id,
                    "mode": mode.as_str(),
                }),
            ))
            .await
            .map_err(|e| e.to_string())?;
        let resolved = resp
            .get("mode")
            .and_then(Value::as_str)
            .and_then(ExecutionMode::parse)
            .unwrap_or(mode);
        return Ok(resolved);
    }
    fallback.set_mode(session_id, mode);
    Ok(mode)
}

async fn acp_get_mode(
    harness: &HarnessRuntime,
    fallback: &PlanService,
    session_id: &str,
) -> ExecutionMode {
    if let Some(bus) = harness
        .event_bus()
        .filter(|b| b.has_handler(TOPIC_PLAN_MODE_GET))
    {
        let principal = PrincipalContext::system();
        if let Ok(resp) = bus
            .request(EventEnvelope::new(
                TOPIC_PLAN_MODE_GET,
                "agistack.agent-runtime",
                &principal,
                json!({ "session_id": session_id }),
            ))
            .await
        {
            if let Some(parsed) = resp
                .get("mode")
                .and_then(Value::as_str)
                .and_then(ExecutionMode::parse)
            {
                return parsed;
            }
        }
    }
    fallback.mode(session_id)
}

async fn acp_get_plan(
    harness: &HarnessRuntime,
    fallback: &PlanService,
    session_id: &str,
) -> Option<PlanDocument> {
    if let Some(bus) = harness
        .event_bus()
        .filter(|b| b.has_handler(TOPIC_PLAN_GET))
    {
        let principal = PrincipalContext::system();
        if let Ok(resp) = bus
            .request(EventEnvelope::new(
                TOPIC_PLAN_GET,
                "agistack.agent-runtime",
                &principal,
                json!({ "session_id": session_id }),
            ))
            .await
        {
            return resp
                .get("plan")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value::<PlanDocument>(v.clone()).ok());
        }
    }
    fallback.get_plan(session_id)
}

pub(crate) fn pending_approval_to_update(pending: &PendingApproval) -> Value {
    json!({
        "sessionUpdate": "approval_required",
        "callId": pending.call_id,
        "toolName": pending.tool_name,
        "kind": pending.kind,
        "reason": pending.reason,
        "options": pending.options,
    })
}

fn emit_unemitted_pending_approvals(
    harness: &HarnessRuntime,
    tx: &mpsc::UnboundedSender<String>,
    target_session: &str,
    emitted_approvals: &mut BTreeSet<String>,
) {
    let pending = harness.list_pending_approvals(target_session);
    emitted_approvals.retain(|id| pending.iter().any(|p| p.call_id == *id));
    for item in pending {
        if emitted_approvals.insert(item.call_id.clone()) {
            send_update(tx, target_session, pending_approval_to_update(&item));
        }
    }
}

fn emit_acp_event(
    harness: &HarnessRuntime,
    tx: &mpsc::UnboundedSender<String>,
    target_session: &str,
    event: HarnessEvent,
    emitted_approvals: &mut BTreeSet<String>,
) {
    if let HarnessEvent::Projection {
        session_id,
        snapshot,
        ..
    } = &event
    {
        if session_id == target_session {
            emitted_approvals.retain(|id| snapshot.pending_hitl_calls.iter().any(|p| p == id));
            if !snapshot.pending_hitl_calls.is_empty() {
                let pending_list = harness.list_pending_approvals(target_session);
                for call_id in &snapshot.pending_hitl_calls {
                    if emitted_approvals.insert(call_id.clone()) {
                        if let Some(item) = pending_list.iter().find(|p| p.call_id == *call_id) {
                            send_update(tx, target_session, pending_approval_to_update(item));
                        } else {
                            send_update(
                                tx,
                                target_session,
                                json!({
                                    "sessionUpdate": "approval_required",
                                    "callId": call_id,
                                }),
                            );
                        }
                    }
                }
            }
        }
        return;
    }

    if let Some(update) = harness_event_to_acp_update(target_session, event) {
        send_update(tx, target_session, update);
    }
}

pub(crate) fn extract_session_id(params: &Value) -> String {
    params
        .get("sessionId")
        .or_else(|| params.get("session_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("acp-default")
        .to_string()
}

pub(crate) fn extract_prompt_text(params: &Value) -> String {
    if let Some(s) = params.get("prompt").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(blocks) = params.get("prompt").and_then(Value::as_array) {
        return blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

fn harness_event_to_acp_update(target_session: &str, event: HarnessEvent) -> Option<Value> {
    match event {
        HarnessEvent::StreamFrame {
            session_id,
            frame: AssistantStreamFrame::Chunk { delta, .. },
            ..
        } if session_id == target_session => match delta {
            CompactStreamFrame::TextDelta { text } => Some(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            })),
            CompactStreamFrame::ThinkingDelta { text } => Some(json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": text }
            })),
            CompactStreamFrame::ToolCallDelta {
                call_id,
                name,
                delta,
            } => Some(json!({
                "sessionUpdate": "tool_call_delta",
                "toolCallId": call_id,
                "name": name,
                "delta": delta,
            })),
        },
        HarnessEvent::SessionEvent {
            session_id, event, ..
        } if session_id == target_session => session_event_to_acp_update(&event.payload),
        _ => None,
    }
}

pub(crate) fn session_event_to_acp_update(payload: &SessionEventPayload) -> Option<Value> {
    match payload {
        SessionEventPayload::AssistantMessage { tool_calls, .. } if !tool_calls.is_empty() => {
            let calls: Vec<Value> = tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "toolCallId": c.call_id,
                        "title": c.name,
                        "status": "in_progress",
                        "rawInput": c.raw_arguments,
                    })
                })
                .collect();
            Some(json!({
                "sessionUpdate": "tool_call",
                "calls": calls,
            }))
        }
        SessionEventPayload::ToolResult {
            call_id,
            content,
            is_error,
            ..
        } => {
            let text = content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call_id,
                "status": if *is_error { "failed" } else { "completed" },
                "output": text,
            }))
        }
        _ => None,
    }
}

fn send_update(tx: &mpsc::UnboundedSender<String>, session_id: &str, update: Value) {
    send_json(
        tx,
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update
            }
        }),
    );
}

fn send_error(tx: &mpsc::UnboundedSender<String>, id: Value, code: i32, message: &str) {
    send_json(
        tx,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    );
}

fn send_json(tx: &mpsc::UnboundedSender<String>, value: Value) {
    if let Ok(raw) = serde_json::to_string(&value) {
        let _ = tx.send(raw);
    }
}

#[cfg(test)]
#[path = "acp_tests.rs"]
mod tests;
