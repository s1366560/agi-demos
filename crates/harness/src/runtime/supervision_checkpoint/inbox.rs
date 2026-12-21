//! Idle wakeups never authorize continuation. Late inputs remain in the
//! ordinary inbox and are claimed by the next admitted step.
use super::{Event, MessageSource, SessionLog, TurnEndReason, RUNTIME};
use agistack_core::agent::{projections::fold_session_inbox, session::InboxTarget};

pub(super) fn blocks_wakeup(log: &SessionLog) -> bool {
    let mut waiting = None;
    for event in log
        .iter_events()
        .rev()
        .take_while(|e| e.seq >= log.inherited_event_count())
    {
        match &event.payload {
            Event::TurnStart { .. } => return false,
            Event::TurnEnd {
                turn,
                reason: TurnEndReason::AwaitingHuman,
            } if waiting.is_none() => {
                waiting = Some(*turn);
            }
            Event::TurnEnd { .. } => return false,
            Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == RUNTIME
                && event_type == "supervisor.review.v1"
                && waiting.is_some_and(|turn| payload["turn"] == turn) =>
            {
                return matches!(payload["decision"].as_str(), Some("unavailable" | "paused"));
            }
            _ => (),
        }
    }
    false
}

/// Only canonical queue appends may follow the terminal event. Lane lengths
/// are checked backwards to exclude rewrites, deletes and insertion at head.
/// Avoid refolding the inbox when the turn end is already the log tail.
pub(super) fn boundary(log: &SessionLog) -> Option<(u32, u64)> {
    let mut lengths = None;
    for event in log
        .iter_events()
        .rev()
        .take_while(|e| e.seq >= log.inherited_event_count())
    {
        match &event.payload {
            Event::TurnEnd {
                turn,
                reason: TurnEndReason::AwaitingHuman,
            } => {
                return Some((*turn, event.seq.checked_add(1)?));
            }
            Event::InboxSpliced {
                target,
                start,
                delete_count: 0,
                inserted,
            } => {
                let [input] = inserted.as_slice() else {
                    return None;
                };
                let allowed = match (&input.source, target) {
                    (MessageSource::User, InboxTarget::NextStep) => true,
                    (
                        MessageSource::SubagentSettled {
                            sender_session_id, ..
                        },
                        _,
                    ) => !sender_session_id.is_empty(),
                    (MessageSource::Injected { producer }, InboxTarget::NextTurn) => {
                        producer == "runtime-subagent"
                            && input.message_id.starts_with("sub-pause-v1:")
                    }
                    _ => false,
                };
                if !allowed || input.message_id.is_empty() {
                    return None;
                }
                if lengths.is_none() {
                    let snapshot = fold_session_inbox(log).ok()?;
                    lengths = Some((snapshot.next_step.len(), snapshot.next_turn.len()));
                }
                let (step, turn) = lengths.as_mut()?;
                let lane = match target {
                    InboxTarget::NextStep => step,
                    InboxTarget::NextTurn => turn,
                };
                *lane = lane.checked_sub(1)?;
                if *lane != *start {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}
