//! Legacy `/api/v1/agent/ws` compatibility bridge projecting `SessionEventEnvelope`
//! and transient `AssistantStreamFrame` into typed `EventEnvelope` wire frames
//! (ADR-0018).

use serde_json::{json, Value};

use crate::agent::events::{derive_event_id, AgentEventType, EventEnvelope};
use crate::agent::projections::AssistantStreamFrame;
use crate::agent::session::{
    CompactStreamFrame, ContentBlock, SessionEventEnvelope, SessionEventPayload, TurnEndReason,
};

/// Map a persistent `SessionEventEnvelope` into zero or more legacy WebSocket
/// `EventEnvelope` frames so existing clients work unchanged during cutover.
pub fn project_session_event_to_ws_envelopes(
    session_id: &str,
    env: &SessionEventEnvelope,
) -> Vec<EventEnvelope> {
    let ts = env.timestamp_ms.to_string();
    let eid = |suffix: &str| derive_event_id(&format!("{session_id}:seq:{}:{suffix}", env.seq));
    let wrap = |kind: AgentEventType, payload: Value, suffix: &str| {
        EventEnvelope::wrap(kind, payload, eid(suffix), ts.clone())
            .with_correlation(session_id, None)
    };

    match &env.payload {
        SessionEventPayload::TurnStart { turn } => vec![wrap(
            AgentEventType::Start,
            json!({ "conversation_id": session_id, "turn": turn }),
            "start",
        )],
        SessionEventPayload::TurnEnd { turn, reason } => {
            let kind = match reason {
                TurnEndReason::Error | TurnEndReason::Refusal => AgentEventType::Error,
                _ => AgentEventType::Complete,
            };
            vec![wrap(
                kind,
                json!({ "conversation_id": session_id, "turn": turn, "reason": reason }),
                "end",
            )]
        }
        SessionEventPayload::UserMessage {
            message_id,
            content,
            source,
        } => vec![wrap(
            AgentEventType::UserMessage,
            json!({
                "conversation_id": session_id,
                "message_id": message_id,
                "content": blocks_to_text(content),
                "source": source,
            }),
            "user",
        )],
        SessionEventPayload::AssistantMessage {
            turn,
            step,
            content,
            tool_calls,
            usage,
            interrupted,
            ..
        } => {
            let mut out = vec![wrap(
                AgentEventType::AssistantMessage,
                json!({
                    "conversation_id": session_id,
                    "turn": turn,
                    "step": step,
                    "content": blocks_to_text(content),
                    "tool_calls": tool_calls,
                    "interrupted": interrupted,
                }),
                "assistant",
            )];
            if let Some(u) = usage {
                out.push(wrap(
                    AgentEventType::CostUpdate,
                    json!({ "conversation_id": session_id, "usage": u }),
                    "cost",
                ));
            }
            out
        }
        SessionEventPayload::ToolCall {
            turn,
            step,
            call_id,
            name,
            raw_arguments,
        } => vec![wrap(
            AgentEventType::Act,
            json!({
                "conversation_id": session_id,
                "execution_id": call_id,
                "tool": name,
                "arguments": raw_arguments,
                "turn": turn,
                "step": step,
            }),
            "act",
        )],
        SessionEventPayload::ToolResult {
            turn,
            step,
            call_id,
            is_error,
            content,
            error,
            meta,
        } => vec![wrap(
            AgentEventType::Observe,
            json!({
                "conversation_id": session_id,
                "execution_id": call_id,
                "is_error": is_error,
                "content": blocks_to_text(content),
                "error": error,
                "meta": meta,
                "turn": turn,
                "step": step,
            }),
            "observe",
        )],
        SessionEventPayload::ToolPtcDispatch {
            parent_call_id,
            sub_call_id,
            name,
            is_error,
            ..
        } => vec![wrap(
            AgentEventType::Status,
            json!({
                "conversation_id": session_id,
                "kind": "ptc_dispatch",
                "parent_call_id": parent_call_id,
                "sub_call_id": sub_call_id,
                "tool": name,
                "is_error": is_error,
            }),
            "ptc",
        )],
        SessionEventPayload::CompactionStart {
            compaction_id,
            turn,
        } => vec![wrap(
            AgentEventType::CompactNeeded,
            json!({ "conversation_id": session_id, "compaction_id": compaction_id, "turn": turn }),
            "cmp_start",
        )],
        SessionEventPayload::CompactionEnd {
            compaction_id,
            turn,
            error,
        } => vec![wrap(
            AgentEventType::ContextCompressed,
            json!({
                "conversation_id": session_id,
                "compaction_id": compaction_id,
                "turn": turn,
                "error": error,
            }),
            "cmp_end",
        )],
        SessionEventPayload::SubagentCatalogAdded { entry } => vec![wrap(
            AgentEventType::Status,
            json!({
                "conversation_id": session_id,
                "kind": "subagent_catalog_added",
                "entry": entry,
            }),
            "subagent",
        )],
        SessionEventPayload::TeamTaskUpdated { snapshot } => vec![wrap(
            AgentEventType::WorkspacePlanUpdated,
            json!({ "conversation_id": session_id, "task": snapshot }),
            "team_task",
        )],
        _ => Vec::new(),
    }
}

pub fn project_stream_frame_to_ws_envelope(
    session_id: &str,
    frame_seq: u64,
    timestamp_ms: u64,
    frame: &AssistantStreamFrame,
) -> EventEnvelope {
    let event_id = derive_event_id(&format!("{session_id}:stream:{frame_seq}"));
    let ts = timestamp_ms.to_string();
    let (kind, payload) = match frame {
        AssistantStreamFrame::Start { turn, step } => (
            AgentEventType::TextStart,
            json!({ "conversation_id": session_id, "turn": turn, "step": step }),
        ),
        AssistantStreamFrame::Chunk { turn, step, delta } => match delta {
            CompactStreamFrame::TextDelta { text } => (
                AgentEventType::TextDelta,
                json!({ "conversation_id": session_id, "turn": turn, "step": step, "text": text }),
            ),
            CompactStreamFrame::ThinkingDelta { text } => (
                AgentEventType::ThoughtDelta,
                json!({ "conversation_id": session_id, "turn": turn, "step": step, "text": text }),
            ),
            CompactStreamFrame::ToolCallDelta { call_id, delta } => (
                AgentEventType::ActDelta,
                json!({ "conversation_id": session_id, "turn": turn, "step": step, "execution_id": call_id, "delta": delta }),
            ),
        },
        AssistantStreamFrame::End {
            turn,
            step,
            interrupted,
        } => (
            AgentEventType::TextEnd,
            json!({ "conversation_id": session_id, "turn": turn, "step": step, "interrupted": interrupted }),
        ),
    };
    EventEnvelope::wrap(kind, payload, event_id, ts).with_correlation(session_id, None)
}

fn blocks_to_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::session::TokenUsage;

    #[test]
    fn ws_compat_maps_session_and_stream_events_to_typed_envelopes() {
        let assistant_env = SessionEventEnvelope {
            seq: 4,
            timestamp_ms: 1000,
            ignorable: false,
            surface_op: None,
            source_event_seqs: vec![],
            generation_digest: String::new(),
            payload: SessionEventPayload::AssistantMessage {
                turn: 1,
                step: 1,
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 10,
                    completion_tokens: 4,
                    cached_tokens: 0,
                }),
                interrupted: false,
            },
        };
        let envelopes = project_session_event_to_ws_envelopes("conv-1", &assistant_env);
        assert_eq!(envelopes.len(), 2);
        assert_eq!(envelopes[0].typed(), Some(AgentEventType::AssistantMessage));
        assert_eq!(envelopes[1].typed(), Some(AgentEventType::CostUpdate));

        let delta = project_stream_frame_to_ws_envelope(
            "conv-1",
            1,
            1005,
            &AssistantStreamFrame::Chunk {
                turn: 1,
                step: 1,
                delta: CompactStreamFrame::TextDelta { text: "hel".into() },
            },
        );
        assert_eq!(delta.typed(), Some(AgentEventType::TextDelta));
    }
}
