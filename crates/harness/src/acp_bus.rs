//! Pure EventBus-driven Agent Client Protocol (ACP) JSON-RPC 2.0 host (`--profile acp`).
//!
//! Zero direct `&HarnessRuntime` bypass: verifies `agistack.agent-runtime` is active
//! on [`HostKernel`], routes all 7 ACP methods strictly via `HostEventBus`, and uses
//! bounded channels for backpressure-safe streaming.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use agistack_core::agent::session::SessionEventPayload;
use agistack_runtime::{EffectStack, EventEnvelope, HostEventBus, HostKernel, PrincipalContext};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::acp_frames::{
    build_wire_projection_resync_update, extract_prompt_text, extract_session_id,
    pending_approval_to_update, send_error, send_json, send_update, session_event_to_acp_update,
    wire_stream_frame_to_acp_update, ACP_OUTBOUND_CHANNEL_CAPACITY,
};
use crate::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_APPROVALS_LIST, TOPIC_AGENT_CMD_AUTHORIZE,
    TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_SNAPSHOT,
    TOPIC_AGENT_SESSION_EVENTS, TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET,
    TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use crate::guards::PendingApproval;
use agistack_plan_todo_contracts::{ExecutionMode, PlanDocument};

const AGENT_RUNTIME_PLUGIN_ID: &str = "agistack.agent-runtime";
const ACP_SOURCE_ID: &str = "host.acp";

/// An alternate agent provider must own the live command, not merely
/// advertise a matching capability.
pub fn ensure_agent_runtime_active(kernel: &HostKernel) -> Result<(), String> {
    let active = kernel
        .events()
        .handled_topics()
        .into_iter()
        .any(|(topic, owner)| {
            topic == TOPIC_AGENT_CMD_SEND
                && kernel.active_manifest(&owner).is_some_and(|m| {
                    owner == AGENT_RUNTIME_PLUGIN_ID
                        || m.provides
                            .iter()
                            .any(|cap| cap == "capability:agent-runtime")
                })
        });
    if !active {
        return Err(format!("missing active {TOPIC_AGENT_CMD_SEND} provider; install a signed {AGENT_RUNTIME_PLUGIN_ID} package with --plugin-package or enable the installed provider"));
    }
    Ok(())
}

/// Run the EventBus-driven streaming ACP server over standard input and output.
pub async fn run_acp_stdio_via_kernel(kernel: &HostKernel) -> std::io::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_acp_io_via_kernel(kernel, stdin, stdout).await
}

/// Run the EventBus-driven ACP JSON-RPC 2.0 loop over arbitrary async streams
/// with bounded output buffering and zero direct `HarnessRuntime` access.
pub async fn run_acp_io_via_kernel<R, W>(
    kernel: &HostKernel,
    mut reader: R,
    mut writer: W,
) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    ensure_agent_runtime_active(kernel).map_err(std::io::Error::other)?;

    let bus = kernel.events().clone();
    let principal = PrincipalContext::local_desktop();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(ACP_OUTBOUND_CHANNEL_CAPACITY);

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
                                    "modes": available_modes(Some(&bus))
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
                if !available_modes(Some(&bus)).contains(&mode.as_str()) {
                    if let Some(id) = id {
                        send_error(&out_tx, id, -32000, "plan mode unavailable").await;
                    }
                    continue;
                }
                if let Err(err) = bus
                    .request(EventEnvelope::new(
                        TOPIC_AGENT_CMD_AUTHORIZE,
                        ACP_SOURCE_ID,
                        &principal,
                        agistack_agent_runtime_contracts::AuthorizeSession {
                            create_if_missing: true,
                            ..agistack_agent_runtime_contracts::AuthorizeSession::existing(&sid)
                        }
                        .payload(),
                    ))
                    .await
                {
                    if let Some(id) = id {
                        send_error(&out_tx, id, -32000, &err.to_string()).await;
                    }
                    continue;
                }
                let resolved_mode =
                    match bus_set_mode(&bus, ACP_SOURCE_ID, &principal, &sid, mode).await {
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
                                "availableModes": available_modes(Some(&bus))
                            }
                        }),
                    )
                    .await;
                }
            }
            "session/load" => {
                let sid = extract_session_id(&params);
                match bus
                    .request(EventEnvelope::new(
                        TOPIC_AGENT_SESSION_EVENTS,
                        ACP_SOURCE_ID,
                        &principal,
                        json!({ "session_id": sid }),
                    ))
                    .await
                {
                    Ok(resp) => {
                        let events = resp
                            .get("events")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for ev in &events {
                            if let Some(payload_val) = ev.get("payload") {
                                if let Ok(payload) = serde_json::from_value::<SessionEventPayload>(
                                    payload_val.clone(),
                                ) {
                                    if let Some(update) = session_event_to_acp_update(&payload) {
                                        send_update(&out_tx, &sid, update).await;
                                    }
                                }
                            }
                        }
                        let mode = bus_get_mode(&bus, &principal, &sid).await;
                        if let Some(id) = id {
                            send_json(
                                &out_tx,
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "sessionId": sid,
                                        "eventCount": events.len(),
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
                    match bus_set_mode(&bus, ACP_SOURCE_ID, &principal, &sid, mode).await {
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
                match bus
                    .request(EventEnvelope::new(
                        TOPIC_AGENT_CMD_CANCEL,
                        ACP_SOURCE_ID,
                        &principal,
                        json!({ "session_id": sid }),
                    ))
                    .await
                {
                    Ok(resp) => {
                        let cancelled = resp
                            .get("cancelled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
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
                    Err(err) => {
                        if let Some(id) = id {
                            send_error(&out_tx, id, -32000, &err.to_string()).await;
                        }
                    }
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
                let decision = params
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("deny")
                    .to_string();
                let text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let bus_bg = bus.clone();
                let p_bg = principal.clone();
                let tx_bg = out_tx.clone();
                tokio::spawn(async move {
                    let res = bus_bg
                        .request(EventEnvelope::new(
                            TOPIC_AGENT_CMD_APPROVAL,
                            ACP_SOURCE_ID,
                            &p_bg,
                            json!({
                                "session_id": sid,
                                "call_id": call_id,
                                "decision": decision,
                                "text": text,
                            }),
                        ))
                        .await;
                    if let Some(id) = id {
                        match res {
                            Ok(val) => {
                                send_json(
                                    &tx_bg,
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "stopReason": val.get("reason").and_then(Value::as_str).unwrap_or("completed"),
                                            "turn": val.get("turn").and_then(Value::as_u64).unwrap_or(0),
                                            "text": val.get("final_text").cloned().unwrap_or(Value::Null),
                                        }
                                    }),
                                )
                                .await;
                            }
                            Err(err) => {
                                send_error(&tx_bg, id, -32000, &err.to_string()).await;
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

                let bus_bg = bus.clone();
                let p_bg = principal.clone();
                let tx_bg = out_tx.clone();
                tokio::spawn(async move {
                    run_prompt_via_bus(bus_bg, p_bg, tx_bg, id, sid, prompt, preset).await;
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

async fn run_prompt_via_bus(
    bus: HostEventBus,
    principal: PrincipalContext,
    tx: mpsc::Sender<String>,
    id: Option<Value>,
    sid: String,
    prompt: String,
    preset: Option<String>,
) {
    let turn_effects = EffectStack::new();
    // A fast model may finish before the asynchronous wire bridge catches up.
    // Serialize completion with in-flight deltas and close this turn's stream.
    let text_stream = Arc::new(tokio::sync::Mutex::new(Some(false)));
    let emitted_approvals = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    let last_seen_seq = Arc::new(Mutex::new(Option::<u64>::None));

    {
        let stream = text_stream.clone();
        let sid_sub = sid.clone();
        let tx_sub = tx.clone();
        let bus_sub = bus.clone();
        let p_sub = principal.clone();
        let emitted_sub = Arc::clone(&emitted_approvals);
        let seq_sub = Arc::clone(&last_seen_seq);
        bus.subscribe(
            ACP_SOURCE_ID,
            "wire.*",
            "*",
            Arc::new(move |env| {
                let stream = stream.clone();
                let target_sid = sid_sub.clone();
                let tx_inner = tx_sub.clone();
                let bus_inner = bus_sub.clone();
                let p_inner = p_sub.clone();
                let emitted_inner = Arc::clone(&emitted_sub);
                let seq_inner = Arc::clone(&seq_sub);
                Box::pin(async move {
                    let frame_sid = env
                        .payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if frame_sid != target_sid {
                        return;
                    }
                    match env.topic.as_str() {
                        TOPIC_WIRE_STREAM_FRAME => {
                            if let Some(update) = wire_stream_frame_to_acp_update(&env.payload) {
                                let mut state = stream.lock().await;
                                let Some(sent) = state.as_mut() else {
                                    return;
                                };
                                *sent |= update["sessionUpdate"] == "agent_message_chunk";
                                send_update(&tx_inner, &target_sid, update).await;
                            }
                        }
                        TOPIC_WIRE_SESSION_EVENT => {
                            if let Some(curr_seq) = env
                                .payload
                                .get("event")
                                .and_then(|e| e.get("seq"))
                                .and_then(Value::as_u64)
                            {
                                let gap = {
                                    let mut guard =
                                        seq_inner.lock().unwrap_or_else(|e| e.into_inner());
                                    let skipped = match *guard {
                                        Some(prev) if curr_seq > prev.saturating_add(1) => {
                                            Some(curr_seq - prev - 1)
                                        }
                                        _ => None,
                                    };
                                    if guard.is_none_or(|prev| curr_seq > prev) {
                                        *guard = Some(curr_seq);
                                    }
                                    skipped
                                };
                                if let Some(skipped) = gap {
                                    if bus_inner.has_handler(TOPIC_AGENT_CMD_SNAPSHOT) {
                                        if let Ok(snap_val) = bus_inner
                                            .request(EventEnvelope::new(
                                                TOPIC_AGENT_CMD_SNAPSHOT,
                                                ACP_SOURCE_ID,
                                                &p_inner,
                                                json!({ "session_id": target_sid }),
                                            ))
                                            .await
                                        {
                                            send_update(
                                                &tx_inner,
                                                &target_sid,
                                                build_wire_projection_resync_update(
                                                    &snap_val, skipped,
                                                ),
                                            )
                                            .await;
                                        }
                                    }
                                }
                            }
                            if let Some(payload_val) =
                                env.payload.get("event").and_then(|e| e.get("payload"))
                            {
                                if let Ok(payload) = serde_json::from_value::<SessionEventPayload>(
                                    payload_val.clone(),
                                ) {
                                    if let Some(update) = session_event_to_acp_update(&payload) {
                                        send_update(&tx_inner, &target_sid, update).await;
                                    }
                                }
                            }
                        }
                        TOPIC_WIRE_PROJECTION => {
                            let pending_ids: Vec<String> = env
                                .payload
                                .get("snapshot")
                                .and_then(|s| s.get("pending_hitl_calls"))
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let new_calls: Vec<String> = {
                                let mut guard =
                                    emitted_inner.lock().unwrap_or_else(|e| e.into_inner());
                                guard.retain(|existing| pending_ids.iter().any(|p| p == existing));
                                pending_ids
                                    .iter()
                                    .filter(|cid| guard.insert((*cid).clone()))
                                    .cloned()
                                    .collect()
                            };
                            if !new_calls.is_empty() {
                                let pending_list =
                                    bus_list_pending_approvals(&bus_inner, &p_inner, &target_sid)
                                        .await;
                                for call_id in new_calls {
                                    if let Some(item) =
                                        pending_list.iter().find(|p| p.call_id == call_id)
                                    {
                                        send_update(
                                            &tx_inner,
                                            &target_sid,
                                            pending_approval_to_update(item),
                                        )
                                        .await;
                                    } else {
                                        send_update(
                                            &tx_inner,
                                            &target_sid,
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
                        _ => {}
                    }
                })
            }),
            &turn_effects,
        );
    }

    let result = bus
        .request(EventEnvelope::new(
            TOPIC_AGENT_CMD_SEND,
            ACP_SOURCE_ID,
            &principal,
            json!({
                "session_id": sid,
                "message": prompt,
                "preset_id": preset,
                "attachment_ids": [],
            }),
        ))
        .await;

    turn_effects.dispose().await;
    let empty = text_stream.lock().await.take() == Some(false);
    if let Some(text) = result
        .as_ref()
        .ok()
        .and_then(|v| v["final_text"].as_str())
        .filter(|text| empty && !text.is_empty())
    {
        send_update(
            &tx,
            &sid,
            json!({
                "sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":text}
            }),
        )
        .await;
    }

    if let Some(plan) = bus_get_plan(&bus, &principal, &sid).await {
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

    let pending_list = bus_list_pending_approvals(&bus, &principal, &sid).await;
    let unemitted: Vec<PendingApproval> = {
        let mut guard = emitted_approvals.lock().unwrap_or_else(|e| e.into_inner());
        pending_list
            .into_iter()
            .filter(|p| guard.insert(p.call_id.clone()))
            .collect()
    };
    for pending in unemitted {
        send_update(&tx, &sid, pending_approval_to_update(&pending)).await;
    }

    if let Some(id) = id {
        match result {
            Ok(val) => {
                send_json(
                    &tx,
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "sessionId": sid,
                            "stopReason": val.get("reason").and_then(Value::as_str).unwrap_or("completed"),
                            "turn": val.get("turn").and_then(Value::as_u64).unwrap_or(0),
                            "steps_executed": val.get("steps_executed").and_then(Value::as_u64).unwrap_or(0),
                            "text": val.get("final_text").cloned().unwrap_or(Value::Null),
                        }
                    }),
                )
                .await;
            }
            Err(err) => {
                send_error(&tx, id, -32000, &err.to_string()).await;
            }
        }
    }
}

pub(crate) fn available_modes(bus: Option<&HostEventBus>) -> &'static [&'static str] {
    // Only a standalone harness without a plugin bus owns local mode state.
    if bus.is_none_or(|bus| bus.has_handler(TOPIC_PLAN_MODE_SET)) {
        &["execute", "plan"]
    } else {
        &["execute"]
    }
}

pub(crate) async fn bus_set_mode(
    bus: &HostEventBus,
    source: &str,
    principal: &PrincipalContext,
    session_id: &str,
    mode: ExecutionMode,
) -> Result<ExecutionMode, String> {
    if !bus.has_handler(TOPIC_PLAN_MODE_SET) {
        return match mode {
            ExecutionMode::Execute => Ok(mode),
            ExecutionMode::Plan => Err("plan mode unavailable".into()),
        };
    }
    let resp = bus
        .request(EventEnvelope::new(
            TOPIC_PLAN_MODE_SET,
            source,
            principal,
            json!({ "session_id": session_id, "mode": mode.as_str() }),
        ))
        .await
        .map_err(|e| e.to_string())?;
    resp.get("mode")
        .and_then(Value::as_str)
        .and_then(ExecutionMode::parse)
        .ok_or_else(|| "invalid plan mode response".into())
}

async fn bus_get_mode(
    bus: &HostEventBus,
    principal: &PrincipalContext,
    session_id: &str,
) -> ExecutionMode {
    if !bus.has_handler(TOPIC_PLAN_MODE_GET) {
        return ExecutionMode::Execute;
    }
    bus.request(EventEnvelope::new(
        TOPIC_PLAN_MODE_GET,
        ACP_SOURCE_ID,
        principal,
        json!({ "session_id": session_id }),
    ))
    .await
    .ok()
    .and_then(|resp| {
        resp.get("mode")
            .and_then(Value::as_str)
            .and_then(ExecutionMode::parse)
    })
    .unwrap_or(ExecutionMode::Execute)
}

async fn bus_get_plan(
    bus: &HostEventBus,
    principal: &PrincipalContext,
    session_id: &str,
) -> Option<PlanDocument> {
    if !bus.has_handler(TOPIC_PLAN_GET) {
        return None;
    }
    let resp = bus
        .request(EventEnvelope::new(
            TOPIC_PLAN_GET,
            ACP_SOURCE_ID,
            principal,
            json!({ "session_id": session_id }),
        ))
        .await
        .ok()?;
    resp.get("plan")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<PlanDocument>(v.clone()).ok())
}

async fn bus_list_pending_approvals(
    bus: &HostEventBus,
    principal: &PrincipalContext,
    session_id: &str,
) -> Vec<PendingApproval> {
    if !bus.has_handler(TOPIC_AGENT_CMD_APPROVALS_LIST) {
        return Vec::new();
    }
    bus.request(EventEnvelope::new(
        TOPIC_AGENT_CMD_APPROVALS_LIST,
        ACP_SOURCE_ID,
        principal,
        json!({ "session_id": session_id }),
    ))
    .await
    .ok()
    .and_then(|resp| resp.get("approvals").cloned())
    .and_then(|v| serde_json::from_value::<Vec<PendingApproval>>(v).ok())
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "acp_bus_tests.rs"]
mod tests;
