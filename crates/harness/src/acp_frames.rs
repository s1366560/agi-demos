//! Shared ACP JSON-RPC 2.0 frame builders, payload translators, and bounded
//! NDJSON sender helpers used by both [`crate::acp`] and [`crate::acp_bus`].

use agistack_core::agent::projections::{AssistantStreamFrame, SessionProjectionsSnapshot};
use agistack_core::agent::session::{CompactStreamFrame, ContentBlock, SessionEventPayload};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::guards::PendingApproval;
use crate::runtime_types::HarnessEvent;

/// Bounded outbound NDJSON queue depth for ACP stdio/stream writers.
pub(crate) const ACP_OUTBOUND_CHANNEL_CAPACITY: usize = 512;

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

pub(crate) fn build_projection_resync_update(
    snapshot: &SessionProjectionsSnapshot,
    skipped: u64,
) -> Value {
    json!({
        "sessionUpdate": "projection_resync",
        "skipped": skipped,
        "eventCount": snapshot.event_count,
        "currentTurn": snapshot.current_turn,
        "pendingHitlCalls": snapshot.pending_hitl_calls,
        "toolCards": snapshot.tool_cards.len(),
    })
}

pub(crate) fn build_wire_projection_resync_update(snapshot_val: &Value, skipped: u64) -> Value {
    let snap = snapshot_val.get("snapshot").unwrap_or(snapshot_val);
    let event_count = snap.get("event_count").and_then(Value::as_u64).unwrap_or(0);
    let current_turn = snap
        .get("current_turn")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let pending_hitl_calls = snap
        .get("pending_hitl_calls")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let tool_cards = snap
        .get("tool_cards")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    json!({
        "sessionUpdate": "projection_resync",
        "skipped": skipped,
        "eventCount": event_count,
        "currentTurn": current_turn,
        "pendingHitlCalls": pending_hitl_calls,
        "toolCards": tool_cards,
    })
}

pub(crate) fn harness_event_to_acp_update(
    target_session: &str,
    event: HarnessEvent,
) -> Option<Value> {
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

pub(crate) fn wire_stream_frame_to_acp_update(payload: &Value) -> Option<Value> {
    let frame = payload.get("frame")?;
    let kind = frame.get("frame").and_then(Value::as_str)?;
    match kind {
        "text_delta" => Some(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": frame.get("text").and_then(Value::as_str).unwrap_or("") }
        })),
        "thinking_delta" => Some(json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": frame.get("text").and_then(Value::as_str).unwrap_or("") }
        })),
        "tool_call_delta" => Some(json!({
            "sessionUpdate": "tool_call_delta",
            "toolCallId": frame.get("call_id").and_then(Value::as_str).unwrap_or(""),
            "name": frame.get("name").cloned().unwrap_or(Value::Null),
            "delta": frame.get("delta").and_then(Value::as_str).unwrap_or(""),
        })),
        _ => None,
    }
}

pub(crate) async fn send_update(tx: &mpsc::Sender<String>, session_id: &str, update: Value) {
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
    )
    .await;
}

pub(crate) async fn send_error(tx: &mpsc::Sender<String>, id: Value, code: i32, message: &str) {
    send_json(
        tx,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    )
    .await;
}

pub(crate) async fn send_json(tx: &mpsc::Sender<String>, value: Value) {
    if let Ok(raw) = serde_json::to_string(&value) {
        let _ = tx.send(raw).await;
    }
}
