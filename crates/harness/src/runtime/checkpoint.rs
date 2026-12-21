use agistack_core::{
    agent::{
        loop_driver::LoopCancellation,
        session::{SessionEventPayload as Event, SessionHeader, SessionLog, TurnEndReason},
    },
    ports::{CoreError, CoreResult},
};

/// Request identity and authority rechecked after acquiring a session actor.
pub struct InputFence<'a> {
    /// Journal attempt identifies a specific writer even if two users choose
    /// the same message ID in a shared session.
    pub operation_attempt: Option<&'a str>,
    pub sender: Option<&'a agistack_runtime::SessionSender>,
    pub admission: Option<super::AgentAdmission>,
    pub message_id: &'a str,
    pub session_created_at_ms: u64,
    pub authorized: &'a (dyn Fn() -> bool + Send + Sync),
}

pub struct ResumeCheckpoint<'a> {
    pub intervention: Option<super::SupervisionIntervention>,
    pub parent_message: &'a str,
    pub tail: u64,
    pub turn: u32,
    pub step: u32,
    pub revision: u64,
    pub upgrade: Option<&'a str>,
}

impl ResumeCheckpoint<'_> {
    /// The operation journal reserves one successor. Only this comparison
    /// against the leased log authorizes it to enter the model loop.
    pub(super) fn remaining_steps(
        &self,
        session: &SessionLog,
        policy: &str,
        current: &SessionHeader,
        operation: Option<&InputFence<'_>>,
        cancel: &LoopCancellation,
    ) -> CoreResult<u32> {
        let stale = || CoreError::Storage("stale checkpoint".into());
        let previous = session
            .iter_events()
            .rev()
            .find_map(|e| match &e.payload {
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID
                    && event_type == "operation.bound.v1" =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .ok_or_else(stale)?;
        let tail = session.last_event().map(|e| &e.payload);
        let mut consumed = self.step.saturating_sub(1);
        let mut checked_tail = session.next_seq();
        let eligible = match self.upgrade {
            None if self.intervention.is_some() => {
                let pause = super::SupervisionPause::read(session, self.parent_message)
                    .ok_or_else(stale)?;
                // Only a supervision checkpoint can tolerate late input.
                // Its reader has verified every event after the paused turn.
                checked_tail = pause.tail;
                consumed = pause.consumed;
                self.intervention.as_ref().is_some_and(|i| {
                    i.pause == pause
                        && pause.turn == self.turn
                        && pause.step == self.step
                        && pause.permits(i.action)
                })
            }
            None => {
                if matches!(tail, Some(Event::TurnEnd { turn, reason: TurnEndReason::Error }) if *turn == self.turn)
                {
                    true
                } else {
                    // Clean mid-turn crash recovery: allow resuming when no TurnEnd was
                    // written for `self.turn`, every ToolCall in the log has a confirmed
                    // non-unknown ToolResult, and no subsequent turn was started.
                    let mut saw_turn_end = false;
                    let mut pending_calls = std::collections::BTreeSet::new();
                    let mut has_unknown_tool = false;
                    for ev in session.iter_events() {
                        match &ev.payload {
                            Event::TurnEnd { turn, .. } if *turn == self.turn => {
                                saw_turn_end = true;
                            }
                            Event::TurnStart { turn } if *turn > self.turn => {
                                saw_turn_end = true;
                            }
                            Event::ToolCall { call_id, .. } => {
                                pending_calls.insert(call_id.as_str());
                            }
                            Event::ToolResult { call_id, error, .. } => {
                                if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                                    has_unknown_tool = true;
                                }
                                pending_calls.remove(call_id.as_str());
                            }
                            _ => {}
                        }
                    }
                    !saw_turn_end && pending_calls.is_empty() && !has_unknown_tool
                }
            }
            Some(id) => {
                operation.is_some_and(|f| f.message_id == self.parent_message)
                    && matches!(tail,Some(Event::PluginCustom{plugin_id,event_type,payload})
                    if plugin_id==agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID && event_type=="upgrade.checkpoint.v1"
                    && payload["state"]=="paused" && payload["witness"]==id
                    && payload["turn"]==self.turn && payload["step"]==self.step
                    && payload["tail"].as_u64().and_then(|n|n.checked_add(1))==Some(self.tail))
            }
        };
        if checked_tail != self.tail
            || previous["message"] != self.parent_message
            || previous["policy"] != policy
            || previous["turn"] != self.turn
            || self.step == 0
            || !eligible
            || !current.visibility.is_public()
            || current.archived
            || cancel.is_cancelled()
            || operation.is_none_or(|f| {
                f.session_created_at_ms != current.created_at_ms || !(f.authorized)()
            })
        {
            return Err(stale());
        }
        previous["limit"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| n.checked_sub(consumed))
            .filter(|n| *n > 0)
            .ok_or_else(stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{
        approval_broker::PendingApproval,
        tests_m2c_iter5_support::{mk_reclaim_cfg, GatedStepModel},
        HarnessRuntime,
    };
    use agistack_adapters_mem::InMemorySessionPersistence;
    use std::sync::Arc;

    #[tokio::test]
    async fn stale_resume_preserves_other_pending_approval() {
        let rt = HarnessRuntime::new(
            mk_reclaim_cfg(),
            Arc::new(InMemorySessionPersistence::new()),
            Arc::new(GatedStepModel::new(None, None)),
        )
        .into_arc();
        rt.create_session_header("s", None, None, None)
            .await
            .unwrap();
        let header = rt.verify_session_tenant("s", "default").await.unwrap();
        let pending = PendingApproval {
            session_id: "s".into(),
            call_id: "id".into(),
            tool_name: "write".into(),
            kind: "tool_approval".into(),
            reason: String::new(),
            raw_arguments: "{}".into(),
            options: vec![],
            created_at_ms: 91,
        };
        rt.approvals.record_pending(pending.clone());
        let fence = InputFence {
            operation_attempt: None,
            sender: None,
            admission: None,
            message_id: "op-resume",
            session_created_at_ms: header.created_at_ms,
            authorized: &|| true,
        };
        let checkpoint = ResumeCheckpoint {
            intervention: None,
            parent_message: "op-parent",
            tail: 1,
            turn: 1,
            step: 1,
            revision: 1,
            upgrade: None,
        };
        assert!(rt
            .resume_operation_for_tenant("s", "default", None, fence, checkpoint)
            .await
            .is_err());
        assert_eq!(rt.list_pending_approvals("s"), vec![pending]);
    }
}
