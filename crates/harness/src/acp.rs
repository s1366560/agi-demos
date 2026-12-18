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

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agistack_runtime::{EventEnvelope, PrincipalContext};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::acp_bus::{available_modes, bus_set_mode};
use crate::acp_frames::{
    build_projection_resync_update, extract_prompt_text, extract_session_id,
    harness_event_to_acp_update, pending_approval_to_update, send_error, send_json, send_update,
    session_event_to_acp_update, ACP_OUTBOUND_CHANNEL_CAPACITY,
};
use crate::event_contracts::{TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET};
use crate::guards::ApprovalDecision;
use crate::runtime_types::HarnessEvent;
use crate::session_actor::HarnessRuntime;
use agistack_plan_todo_contracts::{ExecutionMode, PlanDocument};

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
    let (out_tx, mut out_rx) = mpsc::channel::<String>(ACP_OUTBOUND_CHANNEL_CAPACITY);
    // Local mode state belongs only to harnesses without a plugin event bus.
    let mut fallback_modes = BTreeMap::new();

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
                                    "modes": available_modes(harness.event_bus())
                                }
                            }
                        }),
                    )
                    .await;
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
                if !available_modes(harness.event_bus()).contains(&mode.as_str()) {
                    if let Some(id) = id {
                        send_error(&out_tx, id, -32000, "plan mode unavailable").await;
                    }
                    continue;
                }
                let _ = harness
                    .create_session_header_if_absent_for_tenant(&sid, "default", None, None, None)
                    .await;
                let resolved_mode =
                    match acp_set_mode(harness, &mut fallback_modes, &sid, mode).await {
                        Ok(resolved) => resolved,
                        Err(error) => {
                            if let Some(id) = id {
                                send_error(&out_tx, id, -32000, &error).await;
                            }
                            continue;
                        }
                    };
                if let Some(id) = id {
                    send_json(
                        &out_tx,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": sid,
                                "mode": resolved_mode.as_str(),
                                "availableModes": available_modes(harness.event_bus())
                            }
                        }),
                    )
                    .await;
                }
            }
            "session/load" => {
                let sid = extract_session_id(&params);
                match harness.load_session(&sid).await {
                    Ok(log) => {
                        for ev in log.iter_events() {
                            if let Some(update) = session_event_to_acp_update(&ev.payload) {
                                send_update(&out_tx, &sid, update).await;
                            }
                        }
                        let event_count = log.iter_events().count();
                        let mode = acp_get_mode(harness, &fallback_modes, &sid).await;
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
                            )
                            .await;
                        }
                    }
                    Err(err) => {
                        if let Some(id) = id {
                            send_error(&out_tx, id, -32000, &err.to_string()).await;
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
                    match acp_set_mode(harness, &mut fallback_modes, &sid, mode).await {
                        Ok(resolved) => {
                            if let Some(id) = id {
                                send_json(
                                    &out_tx,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "sessionId": sid, "mode": resolved.as_str() }
                                    }),
                                )
                                .await;
                            }
                        }
                        Err(err) => {
                            if let Some(id) = id {
                                send_error(&out_tx, id, -32000, &err).await;
                            }
                        }
                    }
                } else if let Some(id) = id {
                    send_error(
                        &out_tx,
                        id,
                        -32602,
                        "invalid mode (expected execute or plan)",
                    )
                    .await;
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
                    )
                    .await;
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
                                )
                                .await;
                            }
                        }
                        Err(err) => {
                            if let Some(id) = id {
                                send_error(&tx, id, -32000, &err.to_string()).await;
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
                                        )
                                        .await;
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
                                            )
                                            .await;
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                            tracing::warn!(
                                                session_id = %sid_stream,
                                                skipped = skipped,
                                                "ACP event stream lagged; emitting projection_resync and syncing pending approvals"
                                            );
                                            if let Ok(snap) = h_stream.snapshot(&sid_stream).await {
                                                send_update(
                                                    &tx_stream,
                                                    &sid_stream,
                                                    build_projection_resync_update(&snap, skipped),
                                                )
                                                .await;
                                            }
                                            emit_unemitted_pending_approvals(
                                                &h_stream,
                                                &tx_stream,
                                                &sid_stream,
                                                &mut emitted_approvals,
                                            )
                                            .await;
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

                    if let Some(plan) = acp_get_plan(&h, &sid).await {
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
                        )
                        .await;
                    }
                    for pending in h.list_pending_approvals(&sid) {
                        if !emitted.contains(&pending.call_id) {
                            send_update(&tx, &sid, pending_approval_to_update(&pending)).await;
                        }
                    }

                    if let Some(id) = id {
                        match result {
                            Ok(res) => {
                                send_json(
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
                                )
                                .await;
                            }
                            Err(err) => send_error(&tx, id, -32000, &err.to_string()).await,
                        }
                    }
                });
            }
            other => {
                if let Some(id) = id {
                    send_error(&out_tx, id, -32601, &format!("unknown ACP method: {other}")).await;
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
    fallback: &mut BTreeMap<String, ExecutionMode>,
    session_id: &str,
    mode: ExecutionMode,
) -> Result<ExecutionMode, String> {
    if let Some(bus) = harness.event_bus() {
        return bus_set_mode(
            bus,
            agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
            &PrincipalContext::system(),
            session_id,
            mode,
        )
        .await;
    }
    fallback.insert(session_id.to_owned(), mode);
    Ok(mode)
}

async fn acp_get_mode(
    harness: &HarnessRuntime,
    fallback: &BTreeMap<String, ExecutionMode>,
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
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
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
    fallback.get(session_id).copied().unwrap_or_default()
}

async fn acp_get_plan(harness: &HarnessRuntime, session_id: &str) -> Option<PlanDocument> {
    if let Some(bus) = harness
        .event_bus()
        .filter(|b| b.has_handler(TOPIC_PLAN_GET))
    {
        let principal = PrincipalContext::system();
        if let Ok(resp) = bus
            .request(EventEnvelope::new(
                TOPIC_PLAN_GET,
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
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
    // Standalone ACP tracks modes only. Plan documents belong to the plugin.
    None
}

async fn emit_unemitted_pending_approvals(
    harness: &HarnessRuntime,
    tx: &mpsc::Sender<String>,
    target_session: &str,
    emitted_approvals: &mut BTreeSet<String>,
) {
    let pending = harness.list_pending_approvals(target_session);
    emitted_approvals.retain(|id| pending.iter().any(|p| p.call_id == *id));
    for item in pending {
        if emitted_approvals.insert(item.call_id.clone()) {
            send_update(tx, target_session, pending_approval_to_update(&item)).await;
        }
    }
}

async fn emit_acp_event(
    harness: &HarnessRuntime,
    tx: &mpsc::Sender<String>,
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
                            send_update(tx, target_session, pending_approval_to_update(item)).await;
                        } else {
                            send_update(
                                tx,
                                target_session,
                                json!({
                                    "sessionUpdate": "approval_required",
                                    "callId": call_id,
                                }),
                            )
                            .await;
                        }
                    }
                }
            }
        }
        return;
    }

    if let Some(update) = harness_event_to_acp_update(target_session, event) {
        send_update(tx, target_session, update).await;
    }
}

#[cfg(test)]
#[path = "acp_tests.rs"]
mod tests;
