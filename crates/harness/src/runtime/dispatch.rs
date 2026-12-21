//! Turn dispatch, inline approval resolution, and subagent management facades
//! on `HarnessRuntime`. Live steering, Dekker inbox flush, idle wakeup, and
//! startup durable-inbox recovery live in [`super::steer_inbox`].

use std::sync::atomic::Ordering;
use std::sync::Arc;

use agistack_core::agent::loop_driver::{LoopCancellation, LoopTurnResult};
use agistack_core::agent::session::{MessageSource, TurnEndReason};
use agistack_core::agent::subagent::{SubagentRecordSummary, SubagentSettledEvent};
use agistack_core::ports::{CoreError, CoreResult};

use crate::runtime::actor_registry::{ActiveTurnGuard, SessionSlot, SlotLockGuard};
use crate::runtime::approval_broker::ApprovalDecision;
use crate::runtime::turn_executor::TurnInput;
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;
use crate::subagent_tools::{SubagentSpawnOutcome, SubagentSpawnRequest};

impl HarnessRuntime {
    /// Capture the exact live token. A later turn receives a different
    /// token, so a delayed cancel cannot abort it or clear its approvals.
    pub async fn active_turn_token_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        expected_turn: u32,
    ) -> Option<LoopCancellation> {
        let slot = self.actors.get_existing(session_id).await?;
        let token = slot.cancel.lock().ok()?;
        if expected_turn == 0
            || slot.active_turn_number.load(Ordering::SeqCst) != expected_turn
            || slot.active_tenant_snapshot().as_deref()
                != Some(normalize_tenant_id(expected_tenant).as_str())
        {
            return None;
        }
        token.clone()
    }

    /// Resolve a pending HITL approval or `ask_user` prompt.
    /// When an inline `ApprovalBroker` waiter is live, wakes it immediately WITHOUT
    /// acquiring `slot.lock` (resuming the exact same turn and `call_id`!).
    /// Falls back cleanly to a continuation turn when no inline waiter exists (e.g. post-restart).
    pub async fn resolve_approval(
        &self,
        session_id: &str,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> CoreResult<LoopTurnResult> {
        self.resolve_approval_inner(session_id, None, call_id, decision)
            .await
    }

    pub async fn resolve_approval_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> CoreResult<LoopTurnResult> {
        self.resolve_approval_inner(session_id, Some(expected_tenant), call_id, decision)
            .await
    }

    async fn resolve_approval_inner(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> CoreResult<LoopTurnResult> {
        let inline_resolved = || LoopTurnResult {
            turn: 0,
            steps_executed: 0,
            reason: TurnEndReason::Completed,
            final_text: None,
        };

        // Fast path: live inline waiter already registered (enforces tenant fence lock-free).
        if self
            .approvals
            .resolve_waiter(session_id, expected_tenant, call_id, decision.clone())?
        {
            return Ok(inline_resolved());
        }

        // Verify tenant ownership BEFORE inspecting pending/staged state so unauthorized
        // cross-tenant callers always receive 403 / permission error (never 400 info-leak).
        let norm_expected = expected_tenant.map(normalize_tenant_id);
        if let Some(exp) = expected_tenant {
            let _ = self.verify_session_tenant(session_id, exp).await?;
        }

        // Wait for waiter registration or acquire the live slot WITHOUT ever blocking on
        // `slot.lock` while a turn runs (eliminating AB-BA deadlock vs ApprovalBroker).
        let (slot, turn_guard) = loop {
            if self.approvals.resolve_waiter(
                session_id,
                expected_tenant,
                call_id,
                decision.clone(),
            )? {
                return Ok(inline_resolved());
            }

            if let Some(existing_slot) = self.actors.get_existing(session_id).await {
                let mut slot_rx = existing_slot.subscribe_inbox_state();
                let mut waiter_rx = self.approvals.subscribe_waiter_events();
                let st = *slot_rx.borrow_and_update();
                let _ = waiter_rx.borrow_and_update();

                if st.deleted {
                    return Err(CoreError::Storage(format!(
                        "session '{session_id}' was deleted"
                    )));
                }
                if let Some(ref exp) = norm_expected {
                    if existing_slot.active_tenant_mismatch(exp) {
                        return Err(CoreError::Storage(format!(
                            "session '{session_id}' tenant ownership changed"
                        )));
                    }
                }

                if self.approvals.resolve_waiter(
                    session_id,
                    expected_tenant,
                    call_id,
                    decision.clone(),
                )? {
                    return Ok(inline_resolved());
                }

                let (has_waiter, has_staged, has_pending) =
                    self.approvals.call_presence(session_id, call_id);
                if has_waiter {
                    continue;
                }

                if st.turn_running {
                    if !has_staged && !has_pending {
                        return Err(CoreError::Tool(format!(
                            "no pending approval '{call_id}' for session '{session_id}'"
                        )));
                    }
                    tokio::select! {
                        r = waiter_rx.changed() => {
                            if r.is_err() {
                                return Err(CoreError::Tool(format!(
                                    "no pending approval '{call_id}' for session '{session_id}'"
                                )));
                            }
                        }
                        r = slot_rx.changed() => {
                            if r.is_err() {
                                return Err(CoreError::Storage(format!(
                                    "session '{session_id}' was deleted"
                                )));
                            }
                        }
                    }
                    continue;
                }

                if let Some(guard) = SessionSlot::try_lock_slot(&existing_slot) {
                    if self
                        .actors
                        .is_current_slot(session_id, &existing_slot)
                        .await
                    {
                        existing_slot.touch();
                        break (existing_slot, guard);
                    }
                    drop(guard);
                    continue;
                }

                if !self
                    .actors
                    .is_current_slot(session_id, &existing_slot)
                    .await
                {
                    continue;
                }

                tokio::select! {
                    r = waiter_rx.changed() => {
                        if r.is_err() {
                            return Err(CoreError::Tool(format!(
                                "no pending approval '{call_id}' for session '{session_id}'"
                            )));
                        }
                    }
                    r = slot_rx.changed() => {
                        if r.is_err() {
                            return Err(CoreError::Storage(format!(
                                "session '{session_id}' was deleted"
                            )));
                        }
                    }
                }
            } else {
                let (has_waiter, has_staged, mut has_pending) =
                    self.approvals.call_presence(session_id, call_id);
                if has_waiter {
                    continue;
                }
                if !has_staged && !has_pending {
                    let _ = self.hydrate_pending_approvals(session_id).await;
                    has_pending = self.approvals.has_pending(session_id, call_id);
                }
                if !has_staged && !has_pending {
                    return Err(CoreError::Tool(format!(
                        "no pending approval '{call_id}' for session '{session_id}'"
                    )));
                }
                let _ = self.actors.slot_for(session_id).await;
            }
        };

        // Fallback path (post-restart or pre-seeded ledger entry without an active waiter).
        if self
            .approvals
            .resolve_waiter(session_id, expected_tenant, call_id, decision.clone())?
        {
            return Ok(inline_resolved());
        }
        if let Some(exp) = expected_tenant {
            if let Err(err) = self.verify_session_tenant(session_id, exp).await {
                if matches!(self.persistence.read_header(session_id).await, Ok(None)) {
                    slot.mark_deleted();
                    self.evict_slot_if_current(session_id, &slot).await;
                }
                return Err(err);
            }
        }
        let pending = self
            .take_pending_durable(session_id, call_id)
            .await
            .ok_or_else(|| {
                CoreError::Tool(format!(
                    "no pending approval '{call_id}' for session '{session_id}'"
                ))
            })?;
        let ttl_ms = i64::try_from(self.config.approval_ttl_ms).unwrap_or(i64::MAX);
        if ttl_ms > 0
            && pending.created_at_ms > 1_000_000_000_000
            && chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(pending.created_at_ms)
                >= ttl_ms
        {
            return Err(CoreError::Tool(format!(
                "pending approval '{call_id}' for session '{session_id}' has expired"
            )));
        }

        let (decision_tag, continuation) = match decision {
            ApprovalDecision::ApproveOnce => {
                self.approvals.grant_once_fingerprint(
                    session_id,
                    &pending.tool_name,
                    &pending.raw_arguments,
                );
                let executed = self
                    .execute_approved_pending_tool(session_id, expected_tenant, &pending)
                    .await;
                let msg = match executed {
                    Some(out) => format!(
                        "[HITL Approved Once] Executed '{}' (call_id={}). Output:\n{out}\nSummarize the result.",
                        pending.tool_name, pending.call_id
                    ),
                    None => format!(
                        "[HITL Approved Once] User approved tool '{}' (call_id={}) with arguments {}. Proceed to execute it now.",
                        pending.tool_name, pending.call_id, pending.raw_arguments
                    ),
                };
                ("approve_once", msg)
            }
            ApprovalDecision::ApproveSession => {
                self.approvals
                    .grant_session_tool(session_id, &pending.tool_name);
                let executed = self
                    .execute_approved_pending_tool(session_id, expected_tenant, &pending)
                    .await;
                let msg = match executed {
                    Some(out) => format!(
                        "[HITL Approved Session] Executed '{}' (call_id={}). Output:\n{out}\nSummarize the result.",
                        pending.tool_name, pending.call_id
                    ),
                    None => format!(
                        "[HITL Approved Session] User approved tool '{}' (call_id={}) for the rest of this session. Proceed now.",
                        pending.tool_name, pending.call_id
                    ),
                };
                ("approve_session", msg)
            }
            ApprovalDecision::Deny { reason } => (
                "deny",
                format!(
                    "[HITL Denied] User denied tool '{}' (call_id={}): {}. Do not execute it; continue accordingly.",
                    pending.tool_name, pending.call_id, reason
                ),
            ),
            ApprovalDecision::Answer { text } => (
                "answer",
                format!("[Human Answer to '{}'] {}", pending.reason, text),
            ),
        };

        let source = MessageSource::Injected {
            producer: format!(
                "hitl_resolution|{}|{}|{}",
                decision_tag, pending.call_id, pending.tool_name
            ),
        };
        self.execute_turn_with_post_unlock_drain(
            TurnInput {
                session_id,
                expected_tenant,
                prompt: &continuation,
                operation: None,
                resume: None,
                enqueue_user_prompt: true,
                preset_id: None,
                attachment_ids: &[],
                depth: 0,
                source,
                allowed_tools_override: None,
                max_steps_override: None,
            },
            slot,
            turn_guard,
            None,
        )
        .await
    }

    pub async fn send_message(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> CoreResult<LoopTurnResult> {
        self.send_message_at_depth(TurnInput {
            session_id,
            expected_tenant: None,
            prompt,
            operation: None,
            resume: None,
            enqueue_user_prompt: true,
            preset_id,
            attachment_ids: &[],
            depth: 0,
            source: MessageSource::User,
            allowed_tools_override: None,
            max_steps_override: None,
        })
        .await
    }

    pub async fn send_message_with_attachments(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        attachment_ids: &[String],
    ) -> CoreResult<LoopTurnResult> {
        self.send_message_at_depth(TurnInput {
            session_id,
            expected_tenant: None,
            prompt,
            operation: None,
            resume: None,
            enqueue_user_prompt: true,
            preset_id,
            attachment_ids,
            depth: 0,
            source: MessageSource::User,
            allowed_tools_override: None,
            max_steps_override: None,
        })
        .await
    }

    pub async fn send_message_with_attachments_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        prompt: &str,
        preset_id: Option<&str>,
        attachment_ids: &[String],
    ) -> CoreResult<LoopTurnResult> {
        self.send_operation_for_tenant(
            session_id,
            expected_tenant,
            prompt,
            preset_id,
            attachment_ids,
            None,
        )
        .await
    }

    pub async fn send_operation_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        prompt: &str,
        preset_id: Option<&str>,
        attachment_ids: &[String],
        operation: Option<super::InputFence<'_>>,
    ) -> CoreResult<LoopTurnResult> {
        self.send_message_at_depth(TurnInput {
            session_id,
            expected_tenant: Some(expected_tenant),
            prompt,
            operation,
            resume: None,
            enqueue_user_prompt: true,
            preset_id,
            attachment_ids,
            depth: 0,
            source: MessageSource::User,
            allowed_tools_override: None,
            max_steps_override: None,
        })
        .await
    }

    pub async fn resume_operation_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        preset_id: Option<&str>,
        operation: super::InputFence<'_>,
        checkpoint: super::ResumeCheckpoint<'_>,
    ) -> CoreResult<LoopTurnResult> {
        self.send_message_at_depth(TurnInput {
            session_id,
            expected_tenant: Some(expected_tenant),
            prompt: "",
            operation: Some(operation),
            resume: Some(checkpoint),
            enqueue_user_prompt: false,
            preset_id,
            attachment_ids: &[],
            depth: 0,
            source: MessageSource::User,
            allowed_tools_override: None,
            max_steps_override: None,
        })
        .await
    }

    async fn check_pending_delete_pre_lock(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<()> {
        if let Some(existing) = self.actors.get_existing(session_id).await {
            let pending = match expected_tenant {
                Some(exp) => existing.has_pending_delete_for_tenant(&normalize_tenant_id(exp)),
                None => existing.has_unscoped_pending_delete(),
            };
            if pending {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
        }
        Ok(())
    }

    async fn send_message_at_depth(&self, req: TurnInput<'_>) -> CoreResult<LoopTurnResult> {
        self.check_pending_delete_pre_lock(req.session_id, req.expected_tenant)
            .await?;
        let (slot, turn_guard) = self.acquire_live_slot_for_turn(req.session_id).await?;
        if let Some(fence) = &req.operation {
            let header = self
                .verify_session_tenant(req.session_id, req.expected_tenant.unwrap_or_default())
                .await?;
            if let Some(sender) = fence.sender {
                sender
                    .verify(req.session_id)
                    .await
                    .map_err(|_| CoreError::Storage("stale session sender".into()))?;
            }
            if header.created_at_ms != fence.session_created_at_ms || !(fence.authorized)() {
                return Err(CoreError::Storage("stale agent operation".into()));
            }
        }
        self.execute_turn_with_post_unlock_drain(req, slot, turn_guard, None)
            .await
    }

    pub(crate) async fn run_managed_child_turn(
        &self,
        req: TurnInput<'_>,
        child_cancel: LoopCancellation,
    ) -> CoreResult<LoopTurnResult> {
        self.check_pending_delete_pre_lock(req.session_id, req.expected_tenant)
            .await?;
        let (slot, turn_guard) = self.acquire_live_slot_for_turn(req.session_id).await?;
        self.execute_turn_with_post_unlock_drain(req, slot, turn_guard, Some(child_cancel))
            .await
    }

    pub(crate) async fn execute_turn_with_post_unlock_drain(
        &self,
        req: TurnInput<'_>,
        slot: Arc<SessionSlot>,
        turn_guard: SlotLockGuard,
        cancel_override: Option<LoopCancellation>,
    ) -> CoreResult<LoopTurnResult> {
        let session_id = req.session_id;
        let expected_tenant = req.expected_tenant;
        let (result, post_turn_next_step, resolved_tenant, was_cancelled) = self
            .run_turn_on_locked_slot(req, Arc::clone(&slot), cancel_override)
            .await?;
        drop(turn_guard);
        let extra_next_step = self
            .post_unlock_drain_inbox(&slot, session_id, expected_tenant, &resolved_tenant)
            .await;
        if (post_turn_next_step || extra_next_step)
            && !was_cancelled
            && !slot.is_deleted()
            && !slot.has_pending_delete_for_tenant(&resolved_tenant)
        {
            self.schedule_idle_wakeup(&slot, session_id, expected_tenant.map(normalize_tenant_id));
        }
        result
    }

    async fn run_turn_on_locked_slot(
        &self,
        req: TurnInput<'_>,
        slot: Arc<SessionSlot>,
        cancel_override: Option<LoopCancellation>,
    ) -> CoreResult<(CoreResult<LoopTurnResult>, bool, String, bool)> {
        let session_id = req.session_id;
        let expected_tenant = req.expected_tenant;
        let resolved_tenant = if let Some(expected) = expected_tenant {
            let norm = normalize_tenant_id(expected);
            if slot.is_deleted() || slot.has_pending_delete_for_tenant(&norm) {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
            if let Err(err) = self.verify_session_tenant(session_id, expected).await {
                if matches!(self.persistence.read_header(session_id).await, Ok(None)) {
                    let rest = slot.inbox.drain_all();
                    self.ack_durable_inbox_items(&rest).await;
                    slot.mark_deleted();
                    self.evict_slot_if_current(session_id, &slot).await;
                }
                return Err(err);
            }
            norm
        } else {
            if slot.is_deleted() || slot.has_unscoped_pending_delete() {
                return Err(CoreError::Storage(format!(
                    "session '{session_id}' was deleted"
                )));
            }
            self.persistence
                .read_header(session_id)
                .await?
                .map(|h| normalize_tenant_id(&h.tenant_id))
                .unwrap_or_else(|| "default".to_string())
        };
        if slot.is_deleted() || slot.has_pending_delete_for_tenant(&resolved_tenant) {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        let is_hitl_resolution = matches!(
            &req.source,
            MessageSource::Injected { producer } if producer.starts_with("hitl_resolution|")
        );
        if req.resume.is_some() {
            if !self.approvals.allows_resume(session_id) {
                return Err(CoreError::Storage("approval pending at checkpoint".into()));
            }
        } else if !is_hitl_resolution {
            self.approvals.clear_pending(session_id);
        }

        let cancel = cancel_override.unwrap_or_default();
        let active_guard = ActiveTurnGuard::enter(
            Arc::clone(&slot),
            cancel.clone(),
            resolved_tenant.clone(),
            expected_tenant.is_some(),
        )
        .await;
        if slot.is_deleted() || slot.has_pending_delete_for_tenant(&resolved_tenant) {
            cancel.cancel();
            active_guard.finish().await;
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        }
        let turn = self.run_locked_turn(req, &slot, &cancel);
        let turn_out = if let Some(bus) = self.event_bus() {
            let scope = agistack_runtime::ScopePath::for_session(&resolved_tenant, session_id);
            let principal =
                crate::event_bridge::session_tool_principal(&resolved_tenant, session_id);
            match bus.bind_session_turn(&scope, &principal) {
                Ok(execution) => execution.run(Box::pin(turn)).await,
                Err(err) => Err(CoreError::Tool(err.to_string())),
            }
        } else {
            turn.await
        };
        let was_cancelled = cancel.is_cancelled();
        active_guard.finish().await;
        std::sync::atomic::fence(Ordering::SeqCst);

        let (result, mut post_turn_next_step) = match turn_out {
            Ok((res, ns)) => (res, ns),
            Err(err) => (Err(err), false),
        };
        if slot.inbox.has_items_for_tenant(Some(&resolved_tenant)) {
            if let Ok(ns) = self
                .flush_inbox_while_locked(
                    &slot,
                    session_id,
                    expected_tenant,
                    &resolved_tenant,
                    None,
                )
                .await
            {
                post_turn_next_step |= ns;
            }
        }
        Ok((result, post_turn_next_step, resolved_tenant, was_cancelled))
    }

    pub async fn spawn_subagent_turn(
        self: &Arc<Self>,
        parent_session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome> {
        let req = SubagentSpawnRequest::simple(
            parent_session_id,
            prompt,
            preset_id.map(str::to_string),
            next_depth,
        );
        self.spawn_subagent_managed(req, None).await
    }

    pub async fn spawn_subagent_turn_for_tenant(
        self: &Arc<Self>,
        parent_session_id: &str,
        expected_tenant: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome> {
        let req = SubagentSpawnRequest::simple(
            parent_session_id,
            prompt,
            preset_id.map(str::to_string),
            next_depth,
        );
        self.spawn_subagent_managed(req, Some(expected_tenant))
            .await
    }

    pub async fn spawn_subagent_managed(
        self: &Arc<Self>,
        req: SubagentSpawnRequest,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.subagents
            .spawn_managed(self, req, expected_tenant)
            .await
    }

    pub fn list_subagents(&self, session_id: &str) -> Vec<SubagentRecordSummary> {
        self.subagents.list_for_session(session_id)
    }

    pub fn list_subagents_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> Vec<SubagentRecordSummary> {
        self.subagents
            .list_for_session_for_tenant(session_id, expected_tenant)
    }

    pub fn subagent_depth(&self, session_id: &str) -> u32 {
        self.subagents.depth_for_session(session_id)
    }

    pub fn subagent_depth_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> u32 {
        self.subagents
            .depth_for_session_for_tenant(session_id, expected_tenant)
    }

    pub async fn active_cancel_token(&self, session_id: &str) -> Option<LoopCancellation> {
        let slot = self.actors.get_existing(session_id).await?;
        slot.active_cancel_snapshot()
    }

    pub async fn active_cancel_token_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> Option<LoopCancellation> {
        let target = normalize_tenant_id(expected_tenant);
        let slot = self.actors.get_existing(session_id).await?;
        let (active_tenant, cancel) = slot.active_turn_cancel_snapshot();
        match active_tenant.as_deref() {
            Some(active) if active == target.as_str() => cancel,
            _ => None,
        }
    }

    pub async fn wait_subagent(
        &self,
        caller_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<SubagentSettledEvent> {
        self.wait_subagent_for_tenant(caller_session_id, target, cancel, None)
            .await
    }

    pub async fn wait_subagent_for_tenant(
        &self,
        caller_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SubagentSettledEvent> {
        let active_cancel = if cancel.is_none() {
            match expected_tenant {
                Some(exp) => {
                    self.active_cancel_token_for_tenant(caller_session_id, exp)
                        .await
                }
                None => self.active_cancel_token(caller_session_id).await,
            }
        } else {
            None
        };
        let token = cancel.or(active_cancel.as_ref());
        let result = self
            .subagents
            .wait_subagent_for_tenant(caller_session_id, target, token, expected_tenant)
            .await;
        if matches!(result, Err(CoreError::Plan(_)))
            && !token.is_some_and(LoopCancellation::is_cancelled)
        {
            if let Some(receipt) = self
                .stored_child_receipt(caller_session_id, target, expected_tenant)
                .await?
            {
                return Ok(receipt);
            }
        }
        result
    }

    pub async fn cancel_subagent(
        &self,
        caller_session_id: &str,
        target: &str,
    ) -> CoreResult<Vec<String>> {
        self.cancel_subagent_for_tenant(caller_session_id, target, None)
            .await
    }

    pub async fn cancel_subagent_for_tenant(
        &self,
        caller_session_id: &str,
        target: &str,
        expected_tenant: Option<&str>,
    ) -> CoreResult<Vec<String>> {
        self.subagents
            .cancel_subagent_for_tenant(self, caller_session_id, target, expected_tenant)
            .await
    }
}
