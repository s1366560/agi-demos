//! Deterministic session inbox projection and event-log splice helpers.

use serde::{Deserialize, Serialize};

use crate::agent::session::{
    InboxTarget, MessageSource, QueuedInput, SessionEventEnvelope, SessionEventPayload, SessionLog,
};
use crate::ports::{CoreError, CoreResult};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInboxSnapshot {
    #[serde(default)]
    pub next_turn: Vec<QueuedInput>,
    #[serde(default)]
    pub next_step: Vec<QueuedInput>,
}

pub fn fold_session_inbox(session: &SessionLog) -> CoreResult<SessionInboxSnapshot> {
    let mut snap = SessionInboxSnapshot::default();
    for event in session.iter_events() {
        apply_inbox_event(&mut snap, event)?;
    }
    Ok(snap)
}

pub(super) fn apply_inbox_event(
    snap: &mut SessionInboxSnapshot,
    event: &SessionEventEnvelope,
) -> CoreResult<()> {
    if let SessionEventPayload::InboxSpliced {
        target,
        start,
        delete_count,
        inserted,
    } = &event.payload
    {
        let lane = match target {
            InboxTarget::NextTurn => &mut snap.next_turn,
            InboxTarget::NextStep => &mut snap.next_step,
        };
        let end = start.saturating_add(*delete_count);
        if *start > lane.len() || end > lane.len() {
            return Err(CoreError::Storage(
                "inbox splice bounds exceed active lane".into(),
            ));
        }
        lane.splice(*start..end, inserted.iter().cloned());
    }
    Ok(())
}

pub fn enqueue_session_input(
    session: &mut SessionLog,
    target: InboxTarget,
    input: QueuedInput,
    timestamp_ms: u64,
) -> CoreResult<()> {
    let snap = fold_session_inbox(session)?;
    let duplicate = snap
        .next_turn
        .iter()
        .chain(snap.next_step.iter())
        .any(|existing| existing.message_id == input.message_id);
    if duplicate {
        return Ok(());
    }
    let start = match target {
        InboxTarget::NextTurn => snap.next_turn.len(),
        InboxTarget::NextStep => snap.next_step.len(),
    };
    session.append(
        SessionEventPayload::InboxSpliced {
            target,
            start,
            delete_count: 0,
            inserted: vec![input],
        },
        timestamp_ms,
        None,
        vec![],
        "",
        false,
    )?;
    Ok(())
}

pub fn claim_session_step_batch(
    session: &mut SessionLog,
    is_turn_start: bool,
    timestamp_ms: u64,
) -> CoreResult<Vec<QueuedInput>> {
    let snap = fold_session_inbox(session)?;
    let mut batch = Vec::new();
    if is_turn_start && !snap.next_turn.is_empty() {
        let mut claim_count = snap
            .next_turn
            .iter()
            .take_while(|item| {
                matches!(item.source, MessageSource::SubagentSettled { .. })
                    || item.is_subagent_pause_notice()
            })
            .count();
        if claim_count < snap.next_turn.len() {
            claim_count += 1;
        }
        batch.extend(snap.next_turn.into_iter().take(claim_count));
        session.append(
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextTurn,
                start: 0,
                delete_count: claim_count,
                inserted: vec![],
            },
            timestamp_ms,
            None,
            vec![],
            "",
            false,
        )?;
    }
    if !snap.next_step.is_empty() {
        let len = snap.next_step.len();
        batch.extend(snap.next_step);
        session.append(
            SessionEventPayload::InboxSpliced {
                target: InboxTarget::NextStep,
                start: 0,
                delete_count: len,
                inserted: vec![],
            },
            timestamp_ms,
            None,
            vec![],
            "",
            false,
        )?;
    }
    Ok(batch)
}
