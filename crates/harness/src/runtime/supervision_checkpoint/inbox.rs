//! Idle wakeups never authorize continuation. Late inputs remain in the
//! ordinary inbox and are claimed only when the paused operation continues.
use super::{
    Event, HarnessRuntime, MessageSource, SessionLog, SupervisionAction, SupervisionPause,
    TurnEndReason, RUNTIME,
};
use crate::runtime::{
    actor_registry::SessionSlot, turn_executor::FlushBroadcast, ResumeCheckpoint,
};
use agistack_core::agent::{projections::fold_session_inbox, session::InboxTarget};
use agistack_core::ports::{CoreError, CoreResult};

pub(super) fn blocks_wakeup(log: &SessionLog) -> bool {
    review_stop(log) == Some(TurnEndReason::AwaitingHuman)
}

fn review_stop(log: &SessionLog) -> Option<TurnEndReason> {
    let mut waiting = None;
    for event in log
        .iter_events()
        .rev()
        .take_while(|e| e.seq >= log.inherited_event_count())
    {
        match &event.payload {
            Event::TurnEnd { turn, reason }
                if waiting.is_none()
                    && matches!(
                        reason,
                        TurnEndReason::AwaitingHuman
                            | TurnEndReason::Aborted
                            | TurnEndReason::MaxSteps
                    ) =>
            {
                waiting = Some((*turn, *reason));
            }
            Event::TurnEnd { .. } | Event::TurnStart { .. } => return None,
            Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == RUNTIME
                && event_type == "supervisor.review.v1"
                && waiting.is_some_and(|(turn, _)| payload["turn"] == turn) =>
            {
                let reason = waiting?.1;
                return matches!(
                    (reason, payload["decision"].as_str()),
                    (TurnEndReason::AwaitingHuman, Some("unavailable" | "paused"))
                        | (TurnEndReason::Aborted, Some("cancelled"))
                        | (TurnEndReason::MaxSteps, Some("budget_exhausted"))
                )
                .then_some(reason);
            }
            _ => (),
        }
    }
    None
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
                    (MessageSource::Injected { .. }, InboxTarget::NextTurn) => {
                        input.is_subagent_pause_notice()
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

impl SupervisionPause {
    /// Called under the turn lease after collecting late arrivals, before an
    /// independent prompt replaces a paused task. An admitted continuation
    /// skips this path and consumes the original queue exactly once.
    pub(in crate::runtime) fn discard_paused_steering(
        log: &mut SessionLog,
        now: u64,
    ) -> CoreResult<()> {
        if review_stop(log).is_none() {
            return Ok(());
        }
        Self::discard_user_inputs(log, now, false)
    }

    /// A turn-bound steer can finish its durable write after the last turn
    /// drain. Never wake a cancelled review for it. Keep standalone, unbound
    /// steering and late guidance for resumable pauses on their normal paths.
    pub(in crate::runtime) fn discard_stopped_operations(
        log: &mut SessionLog,
        now: u64,
    ) -> CoreResult<()> {
        if !matches!(
            review_stop(log),
            Some(TurnEndReason::Aborted | TurnEndReason::MaxSteps)
        ) {
            return Ok(());
        }
        Self::discard_user_inputs(log, now, true)
    }

    fn discard_user_inputs(
        log: &mut SessionLog,
        now: u64,
        operations_only: bool,
    ) -> CoreResult<()> {
        let queue = fold_session_inbox(log)?.next_step;
        for (start, input) in queue.into_iter().enumerate().rev() {
            if input.source != MessageSource::User
                || operations_only && !input.message_id.starts_with("op-")
            {
                continue;
            }
            log.append(
                Event::InboxSpliced {
                    target: InboxTarget::NextStep,
                    start,
                    delete_count: 1,
                    inserted: vec![],
                },
                now,
                None,
                vec![],
                "harness-v2",
                false,
            )?;
            log.append(
                Event::PluginCustom {
                    plugin_id: RUNTIME.into(),
                    event_type: "supervisor.steering_discarded.v1".into(),
                    payload: serde_json::json!({"message":input.message_id}),
                },
                now,
                None,
                vec![],
                "harness-v2",
                true,
            )?;
        }
        Ok(())
    }
}

impl HarnessRuntime {
    /// Clear an explicitly ended review only after its cancellation receipt
    /// wins the journal reservation. Independent admissions repeat this check
    /// under lease if this flush was interrupted or a late input races it.
    pub async fn discard_ended_steering(
        &self,
        sid: &str,
        tenant: &str,
        created: u64,
        cp: &ResumeCheckpoint<'_>,
        authorized: &(dyn Fn() -> bool + Send + Sync),
    ) -> CoreResult<()> {
        let stale = || CoreError::Checkpoint("stale supervision cancellation".into());
        let input = cp
            .intervention
            .as_ref()
            .filter(|i| i.action == SupervisionAction::EndTask)
            .ok_or_else(stale)?;
        let slot = self.actors.slot_for(sid).await;
        let _lock = SessionSlot::try_lock_slot(&slot).ok_or_else(stale)?;
        if !self.actors.is_current_slot(sid, &slot).await
            || slot.is_deleted()
            || slot.has_pending_delete_for_tenant(tenant)
            || !authorized()
        {
            return Err(stale());
        }
        let (lease, store) = self
            .acquire_turn_lease_and_persistence(sid, Some(tenant))
            .await?;
        let result = async {
            let mut log = self.load_session(sid).await?;
            if self.verify_session_tenant(sid, tenant).await?.created_at_ms != created
                || SupervisionPause::read(&log, cp.parent_message)
                    .is_none_or(|p| p.tail != cp.tail || p.turn != input.pause.turn)
                || !authorized()
            {
                return Err(stale());
            }
            let before = log.events().len();
            let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
            SupervisionPause::discard_paused_steering(&mut log, now)?;
            if log.events().len() == before {
                return Ok(());
            }
            self.flush_and_broadcast(
                &slot,
                &log,
                FlushBroadcast {
                    session_id: sid,
                    already_persisted: before,
                    already_broadcasted: before,
                    expected_tenant: Some(tenant),
                    broadcast_tenant: Some(tenant),
                    persistence: Some(store.as_ref()),
                },
            )
            .await
        }
        .await;
        if let Some(lease) = lease {
            lease.release().await;
        }
        result
    }
}
