//! Pure helper routines for `AgentLoopDriver`: inbox draining, orphaned tool recovery,
//! partial stream reconstruction, canonical call fingerprinting, and supervisor transcript building.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use crate::agent::inbox::{AgentInbox, InboxDisposition, InboxLane};
use crate::agent::projections::enqueue_session_input;
use crate::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedRole, InboxTarget, MessageSource, QueuedInput,
    SessionEventPayload, SessionLog, SurfaceOp, ToolErrorInfo,
};
use crate::agent::types::{Role, TranscriptEntry};
use crate::ports::{CoreError, CoreResult};

/// Never store arbitrary model or plugin prose in a diagnostic code. The ID
/// is immutable across history reads, including replay from another process.
pub(super) fn attempt_diagnostic(
    error: &CoreError,
    session: &str,
    position: (u32, u32, u32),
    now: u64,
) -> (String, String) {
    use sha2::{Digest, Sha256};
    let (turn, step, attempt) = position;
    let code = match error {
        CoreError::ModelNetwork(e) => return ("SSRF_DENIED".into(), e.diagnostic_id.clone()),
        CoreError::Cancelled(_) => "ABORTED",
        CoreError::Llm(message) => message
            .split(':')
            .next()
            .filter(|code| {
                matches!(
                    *code,
                    "FIRST_TOKEN_TIMEOUT"
                        | "STREAM_IDLE_TIMEOUT"
                        | "STREAM_INTERRUPTED"
                        | "INVALID_STREAM"
                        | "INCOMPLETE_TOOL_CALL"
                        | "OUTPUT_LIMIT"
                        | "ABORTED"
                        | "INSUFFICIENT_QUOTA"
                        | "RATE_LIMITED"
                        | "AUTH_ERROR"
                        | "EMPTY_RESPONSE"
                        | "CONTEXT_WINDOW_EXCEEDED"
                        | "IMAGE_OFFLOAD_REQUIRED"
                        | "TLS_FAILED"
                        | "CONNECT_FAILED"
                        | "TRANSPORT_FAILED"
                )
            })
            .unwrap_or("PROVIDER_FAILURE"),
        _ => "UNCLASSIFIED",
    };
    let id = Sha256::digest(format!("{session}:{turn}:{step}:{attempt}:{now}"));
    (code.into(), format!("LLM-{}", &format!("{id:x}")[..24]))
}

/// Drain epoch-fenced inputs from `AgentInbox` into durable `SessionLog` inbox
/// events so `AgentLoopDriver` and distributed inbox adapters share one authority.
pub fn drain_agent_inbox_to_session(
    inbox: &mut AgentInbox,
    epoch: NonZeroU64,
    session: &mut SessionLog,
    is_turn_start: bool,
    timestamp_ms: u64,
) -> CoreResult<usize> {
    let mut drained = 0usize;
    let lanes: &[InboxLane] = if is_turn_start {
        &[InboxLane::FollowUp, InboxLane::Steer, InboxLane::Inject]
    } else {
        &[InboxLane::Steer, InboxLane::Inject]
    };
    for &lane in lanes {
        while let Some(claim) = inbox.claim_next(lane, epoch)? {
            let target = match lane {
                InboxLane::FollowUp => InboxTarget::NextTurn,
                InboxLane::Steer | InboxLane::Inject => InboxTarget::NextStep,
            };
            let source = match lane {
                InboxLane::FollowUp | InboxLane::Steer => MessageSource::User,
                InboxLane::Inject => MessageSource::Injected {
                    producer: "agent_inbox".into(),
                },
            };
            enqueue_session_input(
                session,
                target,
                QueuedInput {
                    message_id: claim.input().request_id().to_string(),
                    content: vec![ContentBlock::Text {
                        text: claim.input().body().to_string(),
                    }],
                    source,
                },
                timestamp_ms,
            )?;
            inbox.settle(&claim, InboxDisposition::Applied)?;
            drained += 1;
        }
    }
    Ok(drained)
}

/// Provider IDs may be reused across steps. An old result cannot answer
/// a newer call, even when the provider starts counting from zero again.
pub(super) fn pending_calls(
    session: &SessionLog,
) -> Vec<(u32, u32, crate::agent::session::ToolCallSpec)> {
    let mut pending = Vec::new();
    let mut answered = BTreeMap::new();
    for &seq in session.surface().nodes().iter().rev() {
        let Some(ev) = session.event(seq) else {
            continue;
        };
        match &ev.payload {
            SessionEventPayload::ToolResult { call_id, .. } => {
                *answered.entry(call_id).or_insert(0usize) += 1;
            }
            SessionEventPayload::AssistantMessage {
                turn,
                step,
                tool_calls,
                ..
            } => {
                for call in tool_calls.iter().rev() {
                    if let Some(n) = answered.get_mut(&call.call_id).filter(|n| **n > 0) {
                        *n -= 1;
                    } else {
                        pending.push((*turn, *step, call.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    pending.reverse();
    pending
}

/// Synthesize error `ToolResult` events for any active surface `AssistantMessage`
/// tool calls that lack a matching `ToolResult`, preventing HTTP 400 protocol
/// corruption after aborts, supervisor halts, or process crashes.
pub fn recover_orphaned_tool_calls(
    session: &mut SessionLog,
    turn: u32,
    step: u32,
    reason: &str,
    timestamp_ms: u64,
    generation_digest: &str,
) -> CoreResult<usize> {
    let mut recovered = 0usize;
    for (_, _, call) in pending_calls(session) {
        let call_id = call.call_id;
        session.append(
            SessionEventPayload::ToolResult {
                turn,
                step,
                call_id,
                is_error: true,
                content: vec![ContentBlock::Text {
                    text: reason.to_string(),
                }],
                error: Some(ToolErrorInfo {
                    effect: Some(crate::agent::session::ToolEffect::Unknown),
                    name: "ToolCallRecovery".into(),
                    code: "TOOL_CALL_INTERRUPTED".into(),
                    reason: Some(reason.to_string()),
                }),
                meta: None,
            },
            timestamp_ms,
            Some(SurfaceOp::Append),
            vec![],
            generation_digest,
            false,
        )?;
        recovered += 1;
    }
    Ok(recovered)
}

/// Reconstruct coalesced `Thinking` and `Text` blocks from partial stream frames captured
/// before a mid-stream abort. Partial `ToolCallDelta` frames are intentionally excluded so
/// incomplete/unpaired tool calls never enter the active model surface.
pub(crate) fn reconstruct_partial_content(frames: &[CompactStreamFrame]) -> Vec<ContentBlock> {
    let mut blocks: Vec<ContentBlock> = Vec::new();
    for frame in frames {
        match frame {
            CompactStreamFrame::ThinkingDelta { text } if !text.is_empty() => {
                if let Some(ContentBlock::Thinking {
                    text: prev,
                    redacted: false,
                    ..
                }) = blocks.last_mut()
                {
                    prev.push_str(text);
                } else {
                    blocks.push(ContentBlock::Thinking {
                        text: text.clone(),
                        signature: None,
                        redacted: false,
                    });
                }
            }
            CompactStreamFrame::TextDelta { text } if !text.is_empty() => {
                if let Some(ContentBlock::Text { text: prev }) = blocks.last_mut() {
                    prev.push_str(text);
                } else {
                    blocks.push(ContentBlock::Text { text: text.clone() });
                }
            }
            _ => {}
        }
    }
    blocks
}

pub(crate) fn canonical_call_fingerprint(name: &str, raw_arguments: &str) -> String {
    let normalized = serde_json::from_str::<serde_json::Value>(raw_arguments)
        .ok()
        .and_then(|v| serde_jcs::to_string(&v).ok())
        .unwrap_or_else(|| raw_arguments.trim().to_string());
    format!("{name} {normalized}")
}

pub(crate) fn build_supervisor_transcript(
    session: &mut SessionLog,
    max_entries: usize,
    through: Option<u64>,
) -> Vec<TranscriptEntry> {
    let mut derived = session.derive_messages();
    if let Some(seq) = through {
        let Some(index) = derived.iter().rposition(|message| message.seq == seq) else {
            return Vec::new();
        };
        derived.truncate(index + 1);
    }
    let start = derived.len().saturating_sub(max_entries);
    derived[start..]
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            let role = match msg.role {
                DerivedRole::System => Role::Thought,
                DerivedRole::User => Role::Human,
                DerivedRole::Assistant => {
                    if msg.tool_calls.is_empty() {
                        Role::Answer
                    } else {
                        Role::Action
                    }
                }
                DerivedRole::Tool => Role::Observation,
            };
            let mut parts = Vec::new();
            for call in msg.tool_calls.iter().take(8) {
                let name = call.name.chars().take(96).collect::<String>();
                let arguments = call.raw_arguments.chars().take(200).collect::<String>();
                parts.push(format!("call {name}({arguments})"));
            }
            if msg.is_error {
                parts.push("[error]".to_string());
            }
            for block in msg.content.iter().take(8) {
                let snippet = match block {
                    ContentBlock::Text { text } => text.chars().take(400).collect(),
                    ContentBlock::SpillPreview { preview, .. } => {
                        preview.chars().take(200).collect()
                    }
                    ContentBlock::ImageRef { .. } => "[image]".into(),
                    ContentBlock::Thinking { .. } => continue,
                };
                parts.push(snippet);
            }
            TranscriptEntry::new(
                (start + idx + 1) as u64,
                role,
                parts.join(" | ").chars().take(1024).collect::<String>(),
            )
        })
        .collect()
}

pub(crate) fn maybe_emit_request_header(
    session: &mut SessionLog,
    step_header: &crate::agent::session::EpochHeader,
    hook_starts_series: bool,
    last_header_replace_gen: &mut u64,
    now_ms: u64,
    generation_digest: &str,
) -> CoreResult<()> {
    use crate::agent::session::HeaderReason;

    let current_replace_gen = session.surface().replace_generation();
    let compaction_series = current_replace_gen > *last_header_replace_gen;
    let prev_header = session.fold_request_header().cloned();
    match prev_header {
        None => {
            session.append(
                SessionEventPayload::RequestHeader {
                    header: step_header.clone(),
                    reason: HeaderReason::Initial,
                    starts_series: true,
                },
                now_ms,
                None,
                vec![],
                generation_digest,
                false,
            )?;
            *last_header_replace_gen = current_replace_gen;
        }
        Some(prev) if &prev != step_header || hook_starts_series || compaction_series => {
            let reason = if hook_starts_series || compaction_series {
                HeaderReason::Series
            } else {
                HeaderReason::Change
            };
            let starts_series = hook_starts_series
                || compaction_series
                || prev.provider != step_header.provider
                || prev.model != step_header.model
                || prev.tool_names != step_header.tool_names;
            session.append(
                SessionEventPayload::RequestHeader {
                    header: step_header.clone(),
                    reason,
                    starts_series,
                },
                now_ms,
                None,
                vec![],
                generation_digest,
                false,
            )?;
            *last_header_replace_gen = current_replace_gen;
        }
        Some(_) => {}
    }
    Ok(())
}

pub(crate) fn maybe_emit_request_context(
    session: &mut SessionLog,
    step_header: &crate::agent::session::EpochHeader,
    resolved_route: Option<&super::types::ResolvedModelRoute>,
    fallback_window: Option<u64>,
    now_ms: u64,
    generation_digest: &str,
) -> CoreResult<()> {
    use crate::agent::session::RequestContext;

    let ctx = RequestContext {
        provider: resolved_route
            .map(|r| r.provider.clone())
            .unwrap_or_else(|| step_header.provider.clone()),
        model: resolved_route
            .map(|r| r.model.clone())
            .unwrap_or_else(|| step_header.model.clone()),
        context_window: resolved_route
            .and_then(|r| r.context_window)
            .or(fallback_window),
    };
    if session.fold_request_context().as_ref() != Some(&ctx) {
        session.append(
            SessionEventPayload::RequestContext {
                provider: ctx.provider,
                model: ctx.model,
                context_window: ctx.context_window,
            },
            now_ms,
            None,
            vec![],
            generation_digest,
            false,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconstruct_partial_content_coalesces_thinking_and_text_excluding_tool_deltas() {
        let frames = vec![
            CompactStreamFrame::ThinkingDelta {
                text: "plan ".into(),
            },
            CompactStreamFrame::ThinkingDelta {
                text: "step".into(),
            },
            CompactStreamFrame::TextDelta {
                text: "hello ".into(),
            },
            CompactStreamFrame::TextDelta {
                text: "world".into(),
            },
            CompactStreamFrame::ToolCallDelta {
                call_id: "c1".into(),
                name: Some("bash".into()),
                delta: "{\"cmd\":\"ls".into(),
            },
        ];
        let blocks = reconstruct_partial_content(&frames);
        assert_eq!(
            blocks,
            vec![
                ContentBlock::Thinking {
                    text: "plan step".into(),
                    signature: None,
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "hello world".into(),
                },
            ]
        );
    }

    #[test]
    fn reconstruct_partial_content_empty_when_only_tool_deltas() {
        let frames = vec![CompactStreamFrame::ToolCallDelta {
            call_id: "c1".into(),
            name: Some("read".into()),
            delta: "{".into(),
        }];
        assert!(reconstruct_partial_content(&frames).is_empty());
    }
}
