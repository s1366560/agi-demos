//! Derive one child key per immutable parent revision. Reservation of that key is
//! the linearization point, including when a competing client uses a different nonce.
use super::*;
use agistack_contracts::recovery::{
    AgentResumeRequest, AgentSupervisionRequest, SupervisionAction,
};
use agistack_harness::runtime::ResumeCheckpoint;

pub(super) fn retryable(r: &OperationReceipt) -> bool {
    r.failure.as_ref().is_some_and(|f| {
        f.domain == FailureDomain::Model
            && matches!(
                f.code.as_str(),
                "FIRST_TOKEN_TIMEOUT"
                    | "CONNECT_FAILED"
                    | "TRANSPORT_FAILED"
                    | "STREAM_IDLE_TIMEOUT"
                    | "STREAM_INTERRUPTED"
                    | "PARTIAL_RESPONSE"
                    | "RATE_LIMITED"
                    | "PROVIDER_FAILURE"
            )
    })
}

pub(super) fn resumable(r: &OperationReceipt) -> bool {
    (r.status == Status::Failed && retryable(r))
        || (r.status == Status::Unknown
            && r.failure
                .as_ref()
                .is_some_and(|f| f.code == "OPERATION_UNCONFIRMED"))
}

fn successor_at(id: &str, revision: u64) -> String {
    format!("resume-{:x}", Sha256::digest(format!("{id}:{revision}")))
}

pub(super) fn successor(r: &OperationReceipt) -> RuntimeResult<String> {
    if let Some(child) = &r.successor_id {
        return Ok(child.clone());
    }
    let rev = r.revision.ok_or_else(|| error("STALE_OPERATION"))?;
    Ok(successor_at(&r.operation_id, rev))
}

impl Operations {
    pub(super) async fn checkpoint<'a>(
        &self,
        store: &Store,
        r: &'a OperationReceipt,
    ) -> RuntimeResult<ResumeCheckpoint<'a>> {
        let stale = || error("STALE_OPERATION");
        let sid = r.session_id.as_deref().ok_or_else(stale)?;
        let parent_message = r.message_id.as_deref().ok_or_else(stale)?;
        let log = self
            .rt
            .load_session(sid)
            .await
            .map_err(|_| error("OPERATION_STORAGE"))?;
        let last_error_turn = match log.last_event().map(|e| &e.payload) {
            Some(Event::TurnEnd {
                turn,
                reason: TurnEndReason::Error,
            }) => Some(*turn),
            _ => None,
        };
        let is_crash_unknown = r.status == Status::Unknown
            && r.failure
                .as_ref()
                .is_some_and(|f| f.code == "OPERATION_UNCONFIRMED");
        if last_error_turn.is_none() && !is_crash_unknown {
            return Err(stale());
        }
        let record = store.lookup(&r.operation_id).await?.ok_or_else(stale)?;
        let turn = OperationBinding::read(&record, log.iter_events())
            .owned_turn
            .ok_or_else(stale)?;
        if let Some(err_turn) = last_error_turn {
            if err_turn != turn {
                return Err(stale());
            }
        }
        let mut pending = BTreeSet::new();
        let mut saw_turn_end_for_bound = false;
        let mut last_bound = None;
        let mut failed = None;
        let mut last_completed_step = 0u32;
        for e in log.iter_events() {
            match &e.payload {
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == "agistack.agent-runtime"
                    && event_type == "operation.bound.v1" =>
                {
                    last_bound = Some(payload);
                }
                Event::TurnEnd { turn: t, .. } if *t == turn => {
                    saw_turn_end_for_bound = true;
                }
                Event::TurnStart { turn: t } if *t > turn => {
                    return Err(stale());
                }
                Event::ToolCall { call_id, .. } => {
                    pending.insert(call_id);
                }
                Event::ToolResult { call_id, error, .. } => {
                    if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                        return Err(stale());
                    }
                    pending.remove(call_id);
                }
                Event::AssistantAttempt {
                    turn: t,
                    step,
                    failure_code,
                    ..
                } if *t == turn => {
                    failed =
                        if failure_code.as_deref() == r.failure.as_ref().map(|f| f.code.as_str()) {
                            Some(*step)
                        } else {
                            None
                        };
                }
                Event::AssistantMessage {
                    turn: t,
                    step,
                    interrupted: false,
                    ..
                } if *t == turn => {
                    failed = None;
                    last_completed_step = last_completed_step.max(*step);
                }
                _ => {}
            }
        }
        let latest_matches = last_bound.is_some_and(|payload| {
            payload["message"] == parent_message
                && payload["turn"] == turn
                && payload
                    .get("operation_attempt")
                    .is_none_or(|attempt| attempt == &record.attempt)
        });
        if !latest_matches || !pending.is_empty() {
            return Err(stale());
        }
        let step = if last_error_turn.is_some() {
            failed.ok_or_else(stale)?
        } else {
            if saw_turn_end_for_bound {
                return Err(stale());
            }
            last_completed_step.saturating_add(1).max(1)
        };
        Ok(ResumeCheckpoint {
            upgrade: None,
            intervention: None,
            parent_message,
            tail: log.next_seq(),
            turn,
            step,
            revision: r.revision.ok_or_else(stale)?,
        })
    }

    pub(super) async fn resume(
        &self,
        store: &Store,
        id: &str,
        req: AgentResumeRequest,
    ) -> RuntimeResult<OperationReceipt> {
        self.continue_operation(store, id, req, None).await
    }

    pub(super) async fn continue_operation(
        &self,
        store: &Store,
        id: &str,
        req: AgentResumeRequest,
        decision: Option<AgentSupervisionRequest>,
    ) -> RuntimeResult<OperationReceipt> {
        if !valid_operation_id(id) || !valid_operation_id(&req.request_id) {
            return Err(error("INVALID_OPERATION"));
        }
        let sid = &req.session_id;
        let (session_owner, session_created) = self.session(store, sid, false).await?;
        let parent = store
            .lookup(id)
            .await?
            .filter(|p| {
                !p.remote && p.sender.is_none()
                    && p.session_owner == session_owner
                    && p.session_created == session_created
                    && p.receipt.session_id.as_deref() == Some(sid)
                    // An early reservation can outlive its parent's Accepted
                    // revision. Only that exact existing key may be retried.
                    && (p.receipt.revision == Some(req.expected_revision)
                        || p.receipt.successor_id.as_ref().is_some_and(|child| {
                            *child == successor_at(id, req.expected_revision)
                        }))
            })
            .ok_or_else(|| error("STALE_OPERATION"))?;
        let ending = decision
            .as_ref()
            .is_some_and(|d| d.action == SupervisionAction::EndTask);
        if !ending {
            store.host.require_capability(&session_owner, "llm:use")?;
        }
        let preset = parent.preset.clone();
        let r = self.reconcile(store, parent).await?;
        let eligible = if decision.is_some() {
            supervision::is_pause(&r)
        } else {
            resumable(&r)
        };
        if !eligible || !store.authorized() {
            return Err(error("STALE_OPERATION"));
        }
        let child = successor(&r)?;
        let digest = match &decision {
            Some(d) => supervision::digest(d)?,
            None => format!("resume:{child}"),
        };
        if let Some(old) = store.lookup(&child).await? {
            if old.parent.as_deref() != Some(id) || old.digest != digest {
                return Err(error("OPERATION_CONFLICT"));
            }
            if old.receipt.status != Status::Accepted
                || self
                    .live
                    .lock()
                    .is_ok_and(|active| active.contains(&old.attempt))
            {
                return self.reconcile(store, old).await;
            }
        } else if r.successor_id.is_some() {
            return Err(error("STALE_OPERATION"));
        }
        let binding = if ending {
            None
        } else {
            Some(store.host.bind_execution(&store.principal)?)
        };
        let admission = if ending {
            None
        } else {
            self.rt
                .reserve_plugin_input()
                .map_err(|_| error("PLUGIN_UPDATING"))?
        };
        let checkpoint = if let Some(d) = &decision {
            self.supervision_checkpoint(store, &r, d).await
        } else {
            self.checkpoint(store, &r).await
        };
        let cp = match checkpoint {
            Ok(cp) => cp,
            Err(err) => {
                if let Some(old) = store
                    .lookup(&child)
                    .await?
                    .filter(|o| o.parent.as_deref() == Some(id) && o.digest == digest)
                {
                    return self.reconcile(store, old).await;
                }
                return Err(err);
            }
        };
        let mut receipt = OperationReceipt::new(
            &child,
            if ending {
                Status::Cancelled
            } else {
                Status::Accepted
            },
        );
        receipt.request_id = Some(req.request_id.clone());
        receipt.session_id = Some(sid.clone());
        let message = format!("op-{child}");
        receipt.message_id = Some(message.clone());
        let mut record = Record {
            remote: false,
            sender: None,
            receipt,
            attempt: Uuid::new_v4().to_string(),
            parent: Some(id.into()),
            preset,
            digest,
            floor: cp.tail,
            session_owner,
            session_created,
            cancel_turn: None,
        };
        let input = match &decision {
            Some(d) => serde_json::to_string(d),
            None => serde_json::to_string(&req),
        }
        .map_err(|_| error("INVALID_OPERATION"))?;
        if let Some(old) = store.commit(&mut record, Some(&input)).await? {
            // A lost reservation ACK is recoverable only while the session
            // still ends at the parent's exact tail. The nonempty append
            // before inference fences contenders from other host processes.
            if old.receipt.status != Status::Accepted || old.floor != cp.tail {
                return self.reconcile(store, old).await;
            }
            record = old;
        }
        let Some(binding) = binding else {
            // The cancellation receipt is final. New independent admissions
            // also drop the old guidance if this best-effort flush loses a race.
            let _ = Box::pin(self.rt.discard_ended_steering(
                sid,
                &record.session_owner,
                record.session_created,
                &cp,
                &|| store.authorized(),
            ))
            .await;
            return Ok(record.receipt);
        };
        let admitted = self
            .live
            .lock()
            .map_err(|_| error("OPERATION_STORAGE"))?
            .insert(record.attempt.clone());
        if !admitted {
            return self.reconcile(store, record).await;
        }
        // A renderer can disappear during a signed swap. Only the holder
        // of the durable reservation may outlive its HTTP response. Explicit
        // stop, lease and authority checks still belong to the harness.
        let ops = self.clone();
        let store = store.clone();
        let ResumeCheckpoint {
            tail,
            turn,
            step,
            revision,
            intervention,
            ..
        } = cp;
        tokio::spawn(async move {
            binding
                .run(async move {
                    let store = &store;
                    let sid = &req.session_id;
                    let cp = ResumeCheckpoint {
                        parent_message: r
                            .message_id
                            .as_deref()
                            .ok_or_else(|| error("STALE_OPERATION"))?,
                        tail,
                        turn,
                        step,
                        revision,
                        upgrade: None,
                        intervention,
                    };
                    let _attempt = Attempt(&ops, record.attempt.clone());
                    let fence = InputFence {
                        operation_attempt: Some(&record.attempt),
                        admission: recovery::track(admission, store, &record),
                        message_id: &message,
                        session_created_at_ms: session_created,
                        sender: None,
                        authorized: &|| {
                            store.authorized()
                                && store
                                    .host
                                    .require_capability(&record.session_owner, "llm:use")
                                    .is_ok()
                        },
                    };
                    let result = agistack_harness::event_bridge::with_tool_owner(
                        sid,
                        &store.journal,
                        Box::pin(ops.rt.resume_operation_for_tenant(
                            sid,
                            &record.session_owner,
                            record.preset.as_deref(),
                            fence,
                            cp,
                        )),
                    )
                    .await;
                    record.receipt = ops.reconcile(store, record.clone()).await?;
                    if result.is_err()
                        && matches!(record.receipt.status, Status::Running | Status::Accepted)
                    {
                        // A competing writer can still own this reservation. Never seal
                        // it as unknown and prevent the owner from committing its result.
                        record.receipt.status = Status::Unknown;
                        record.receipt.failure = Some(
                            FailureInfo::new(FailureDomain::Coordination, "CHECKPOINT_UNCONFIRMED")
                                .operation(&child),
                        );
                        return Ok(record.receipt);
                    }
                    if matches!(record.receipt.status, Status::Running | Status::Accepted) {
                        record.receipt.status = match result {
                            Ok(out) => status(store, out.reason, false).await?,
                            Err(_) => Status::Unknown,
                        };
                    }
                    Ok(store
                        .commit(&mut record, None)
                        .await?
                        .unwrap_or(record)
                        .receipt)
                })
                .await
        })
        .await
        .map_err(|_| error("OPERATION_STORAGE"))?
    }
}
