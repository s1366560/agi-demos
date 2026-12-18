use agistack_core::{
    agent::{
        loop_driver::LoopCancellation,
        session::{SessionEventPayload as Event, SessionHeader, SessionLog, TurnEndReason},
    },
    ports::{CoreError, CoreResult},
};

/// Request identity and authority rechecked after acquiring a session actor.
pub struct InputFence<'a> {
    pub admission: Option<super::AgentAdmission>,
    pub message_id: &'a str,
    pub session_created_at_ms: u64,
    pub authorized: &'a (dyn Fn() -> bool + Send + Sync),
}

pub struct ResumeCheckpoint<'a> {
    pub parent_message: &'a str,
    pub tail: u64,
    pub turn: u32,
    pub step: u32,
    pub revision: u64,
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
                } if plugin_id == "agistack.agent-runtime"
                    && event_type == "operation.bound.v1" =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .ok_or_else(stale)?;
        if session.next_seq() != self.tail
            || previous["message"] != self.parent_message
            || previous["policy"] != policy
            || previous["turn"] != self.turn
            || self.step == 0
            || !matches!(session.events().last().map(|e|&e.payload),Some(Event::TurnEnd{turn,reason:TurnEndReason::Error}) if *turn==self.turn)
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
            .and_then(|n| n.checked_sub(self.step - 1))
            .filter(|n| *n > 0)
            .ok_or_else(stale)
    }
}
