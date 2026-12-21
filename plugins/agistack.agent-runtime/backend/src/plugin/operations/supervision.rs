//! Supervision decisions are bound to one operation revision. They are never
//! inferred from the text of a user message or a generic approval response.
use super::*;
use agistack_contracts::recovery::{
    AgentResumeRequest, AgentSupervisionRequest, RecoveryAction, SupervisionAction,
    SupervisionRestriction as Restriction, SupervisionTarget,
};
use agistack_harness::runtime::{ResumeCheckpoint, SupervisionIntervention, SupervisionPause};

pub(super) fn is_pause(r: &OperationReceipt) -> bool {
    r.status == Status::AwaitingUser
        && r.failure.as_ref().is_some_and(|f| {
            f.domain == FailureDomain::Coordination
                && matches!(f.code.as_str(), "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED")
        })
}

pub(super) fn digest(d: &AgentSupervisionRequest) -> RuntimeResult<String> {
    let bytes = serde_json::to_vec(&(d.action, &d.guidance, &d.confirmed_binding))
        .map_err(|_| error("INVALID_OPERATION"))?;
    Ok(format!("supervision:{:x}", Sha256::digest(bytes)))
}

fn hint(action: SupervisionAction) -> RecoveryAction {
    match action {
        SupervisionAction::Guide => RecoveryAction::Guide,
        SupervisionAction::SkipOnce => RecoveryAction::SkipOnce,
        SupervisionAction::Reassess => RecoveryAction::Reassess,
        SupervisionAction::EndTask => RecoveryAction::EndTask,
    }
}

fn stale() -> RuntimeError {
    error("STALE_OPERATION")
}

pub(super) fn validate(request: &AgentSupervisionRequest) -> RuntimeResult<()> {
    if request
        .guidance
        .as_ref()
        .is_some_and(|s| s.len() > 2048 || s.trim().is_empty())
        || (request.action == SupervisionAction::Guide && request.guidance.is_none())
        || (request.action == SupervisionAction::EndTask && request.guidance.is_some())
    {
        return Err(error("INVALID_OPERATION"));
    }
    Ok(())
}

struct Boundary {
    pause: SupervisionPause,
    target: Result<SupervisionTarget, Restriction>,
    tail: u64,
}

impl Boundary {
    fn changed(&self, target: &SupervisionTarget) -> bool {
        self.pause.binding.as_ref() != Some(&target.binding)
    }
}

impl Operations {
    async fn boundary(&self, store: &Store, r: &OperationReceipt) -> RuntimeResult<Boundary> {
        let sid = r.session_id.as_deref().ok_or_else(stale)?;
        let message = r.message_id.as_deref().ok_or_else(stale)?;
        let log = self
            .rt
            .load_session(sid)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?;
        let mut pause = SupervisionPause::read(&log, message).ok_or_else(stale)?;
        if !is_pause(r)
            || r.failure
                .as_ref()
                .is_none_or(|f| (f.code == "SUPERVISOR_UNAVAILABLE") != pause.unavailable)
        {
            return Err(stale());
        }
        let record = store.lookup(&r.operation_id).await?.ok_or_else(stale)?;
        // Message IDs are scoped by user in the journal but shared across
        // the session log. Require the same server-issued attempt. For old
        // rows, only an unambiguous binding or its upgrade chain is usable.
        let mut last_turn = None;
        for seq in record.floor..pause.tail {
            let Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } = &log.event(seq).ok_or_else(stale)?.payload
            else {
                continue;
            };
            if plugin_id != "agistack.agent-runtime"
                || event_type != "operation.bound.v1"
                || payload["message"] != message
            {
                continue;
            }
            if !payload["operation_attempt"].is_null()
                && payload["operation_attempt"] != record.attempt
            {
                return Err(stale());
            }
            if let Some(previous) = last_turn {
                if payload["parent"]["message"] != message || payload["parent"]["turn"] != previous
                {
                    return Err(stale());
                }
            }
            last_turn = Some(payload["turn"].as_u64().ok_or_else(stale)?);
        }
        if last_turn != Some(u64::from(pause.turn)) {
            return Err(stale());
        }
        if pause.restriction.is_none() {
            pause.restriction = self
                .rt
                .check_supervision_environment(
                    &log,
                    &pause,
                    &record.session_owner,
                    record.session_created,
                    record.preset.as_deref(),
                )
                .await
                .err();
        }
        let target = store
            .host
            .require_capability(&record.session_owner, "llm:use")
            .map_err(|_| Restriction::Access)
            .and_then(|_| self.rt.supervision_target(sid));
        Ok(Boundary {
            tail: pause.tail,
            pause,
            target,
        })
    }

    pub(super) async fn supervision_actions(
        &self,
        store: &Store,
        r: &mut OperationReceipt,
    ) -> RuntimeResult<()> {
        let child = resume::successor(r)?;
        if let Some(next) = store.lookup(&child).await? {
            if next.parent.as_ref() != Some(&r.operation_id)
                || next.receipt.session_id != r.session_id
            {
                return Err(stale());
            }
            r.successor_id = Some(child);
            // A crash after reservation but before the first append leaves a
            // unique saved decision. Offer only that decision, never a new one.
            let active = self
                .live
                .lock()
                .map_err(|_| error("OPERATION_STORAGE"))?
                .contains(&next.attempt);
            if !active {
                if let Some(input) = store.decision(&next).await? {
                    if self
                        .supervision_checkpoint(store, r, &input)
                        .await
                        .is_ok_and(|cp| cp.tail == next.floor)
                    {
                        r.reserved_supervision_action = Some(input.action);
                        if let Some(f) = &mut r.failure {
                            f.actions.push(hint(input.action));
                        }
                    }
                }
            }
            return Ok(());
        }
        if r.successor_id.is_some() {
            return Ok(());
        }
        let Ok(boundary) = self.boundary(store, r).await else {
            r.supervision_restriction = Some(Restriction::History);
            return Ok(());
        };
        let Some(f) = &mut r.failure else {
            return Ok(());
        };
        f.actions.push(RecoveryAction::EndTask);
        r.supervision_restriction = boundary
            .pause
            .restriction
            .or_else(|| boundary.target.as_ref().err().copied());
        if let Ok(target) = &boundary.target {
            if boundary.changed(target) {
                r.supervision_target = Some(target.clone());
            }
            for (action, hint) in [
                (SupervisionAction::Reassess, RecoveryAction::Reassess),
                (SupervisionAction::Guide, RecoveryAction::Guide),
                (SupervisionAction::SkipOnce, RecoveryAction::SkipOnce),
            ] {
                if boundary.pause.permits(action)
                    && !(action == SupervisionAction::SkipOnce && boundary.changed(target))
                {
                    f.actions.push(hint);
                }
            }
        }
        Ok(())
    }

    pub(super) async fn supervision_checkpoint<'a>(
        &self,
        store: &Store,
        r: &'a OperationReceipt,
        req: &AgentSupervisionRequest,
    ) -> RuntimeResult<ResumeCheckpoint<'a>> {
        let b = self.boundary(store, r).await?;
        if !b.pause.permits(req.action) {
            return Err(stale());
        }
        let binding = if req.action == SupervisionAction::EndTask {
            String::new()
        } else {
            let target = b.target.as_ref().map_err(|_| stale())?;
            if (b.changed(target)
                && (req.action == SupervisionAction::SkipOnce
                    || req.confirmed_binding.as_ref() != Some(&target.binding)))
                || req
                    .confirmed_binding
                    .as_ref()
                    .is_some_and(|s| s != &target.binding)
            {
                return Err(stale());
            }
            target.binding.clone()
        };
        Ok(ResumeCheckpoint {
            turn: b.pause.turn,
            step: b.pause.step,
            tail: b.tail,
            revision: r.revision.ok_or_else(stale)?,
            parent_message: r.message_id.as_deref().ok_or_else(stale)?,
            upgrade: None,
            intervention: Some(SupervisionIntervention {
                confirmed_target: b
                    .target
                    .as_ref()
                    .ok()
                    .filter(|t| b.changed(t) && req.action != SupervisionAction::EndTask)
                    .cloned(),
                pause: b.pause,
                action: req.action,
                guidance: req.guidance.clone(),
                binding,
            }),
        })
    }

    pub(super) async fn retry_supervision(
        &self,
        store: &Store,
        id: &str,
        request: AgentSupervisionRequest,
    ) -> RuntimeResult<OperationReceipt> {
        if request.confirmed_binding.is_some()
            || request.guidance.is_some()
            || !valid_operation_id(&request.request_id)
        {
            return Err(error("INVALID_OPERATION"));
        }
        let parent = self.query(store, &request.session_id, id).await?;
        if parent.revision != Some(request.expected_revision)
            || parent.reserved_supervision_action != Some(request.action)
        {
            return Err(stale());
        }
        let child = store
            .lookup(parent.successor_id.as_deref().ok_or_else(stale)?)
            .await?
            .ok_or_else(stale)?;
        let saved = store.decision(&child).await?.ok_or_else(stale)?;
        if saved.action != request.action
            || child.parent.as_deref() != Some(id)
            || saved.session_id != request.session_id
        {
            return Err(stale());
        }
        self.supervise(store, id, saved).await
    }

    pub(super) async fn supervise(
        &self,
        store: &Store,
        id: &str,
        req: AgentSupervisionRequest,
    ) -> RuntimeResult<OperationReceipt> {
        validate(&req)?;
        let origin = AgentResumeRequest {
            request_id: req.request_id.clone(),
            session_id: req.session_id.clone(),
            expected_revision: req.expected_revision,
        };
        self.continue_operation(store, id, origin, Some(req)).await
    }
}
