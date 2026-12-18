use serde_json::{json, Value};
// Only durable local evidence may make a failed internal turn retryable.
// A routed reply, an orphan or an unknown result cannot prove non-execution.
pub(super) fn record_turn_effects(
    reply: &mut Value,
    turn: u32,
    events: &[agistack_core::agent::session::SessionEventEnvelope],
) {
    use agistack_core::agent::session::SessionEventPayload as Event;
    let mut calls = std::collections::BTreeSet::new();
    let mut dispatched = false;
    let mut timeout = false;
    let mut started = false;
    for event in events {
        match &event.payload {
            Event::TurnStart { turn: t } if *t == turn => started = true,
            Event::ToolCall {
                turn: t, call_id, ..
            } if *t == turn => {
                dispatched = true;
                if !calls.insert(call_id) {
                    return;
                }
            }
            Event::ToolResult {
                turn: t,
                call_id,
                error,
                ..
            } if *t == turn => {
                if error.as_ref().is_some_and(|err| err.outcome_unknown()) || !calls.remove(call_id)
                {
                    return;
                }
            }
            Event::AssistantAttempt {
                turn: t,
                failure_code,
                stream,
                ..
            } if *t == turn => {
                timeout =
                    stream.is_empty() && failure_code.as_deref() == Some("FIRST_TOKEN_TIMEOUT");
            }
            Event::AssistantMessage { turn: t, .. } if *t == turn => dispatched = true,
            Event::TurnEnd { turn: t, .. } if *t == turn && started => {
                reply["effect_unconfirmed"] = json!(!calls.is_empty());
                reply["retry_without_effect"] =
                    json!(!dispatched && timeout && reply["reason"] == "error");
                return;
            }
            _ => (),
        }
    }
}
