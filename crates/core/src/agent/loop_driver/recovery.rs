//! Host-observed effect evidence survives compaction and process restarts.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Build once for a turn, keyed by canonical arguments rather than generated
/// call IDs. A model must not replay an unverified write with a fresh ID.
pub(super) fn unresolved_calls(session: &SessionLog) -> BTreeSet<String> {
    let mut calls = BTreeMap::new();
    let mut blocked = BTreeSet::new();
    for event in session.iter_events() {
        match &event.payload {
            SessionEventPayload::AssistantMessage { tool_calls, .. } => {
                for call in tool_calls {
                    calls.insert(&call.call_id, (&call.name, &call.raw_arguments));
                }
            }
            SessionEventPayload::ToolCall {
                call_id,
                name,
                raw_arguments,
                ..
            } => {
                calls.insert(call_id, (name, raw_arguments));
            }
            SessionEventPayload::ToolResult { call_id, error, .. } => {
                if let Some((name, arguments)) = calls.remove(call_id) {
                    if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                        blocked.insert(canonical_call_fingerprint(name, arguments));
                    }
                }
            }
            _ => (),
        }
    }
    blocked
}

impl AgentLoopDriver<'_> {
    pub(super) fn append_tool_outcome(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        outcome: ToolPipelineOutcome,
        blocked: &mut Option<TurnEndReason>,
        generation_digest: &str,
    ) -> CoreResult<()> {
        if outcome.error.as_ref().is_some_and(|e| e.outcome_unknown()) {
            *blocked = Some(TurnEndReason::Error);
        } else if blocked.is_none()
            && outcome
                .error
                .as_ref()
                .is_some_and(|e| e.code == "APPROVAL_REQUIRED" || e.code == "AWAITING_HUMAN")
        {
            *blocked = Some(TurnEndReason::AwaitingHuman);
        }
        session.append(
            SessionEventPayload::ToolResult {
                turn,
                step,
                call_id: outcome.call_id,
                is_error: outcome.is_error,
                content: outcome.content,
                error: outcome.error,
                meta: outcome.meta,
            },
            self.now_ms(),
            Some(SurfaceOp::Append),
            vec![],
            generation_digest,
            false,
        )?;
        Ok(())
    }
}
