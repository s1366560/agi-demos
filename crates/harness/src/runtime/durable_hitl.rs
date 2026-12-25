//! Durable HITL hydration from `SessionLog` across host restarts, fenced parked
//! `ask_user` continuation, and direct re-execution of approved parked tool calls.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use agistack_core::agent::loop_driver::LoopTurnResult;
use agistack_core::agent::session::{
    MessageSource, SessionEventPayload, SessionLog, TurnEndReason,
};
use agistack_core::ports::{CoreResult, ToolHost};

use crate::event_bridge::{session_tool_principal, EventBusToolHost};
use crate::runtime::actor_registry::SessionSlot;
use crate::runtime::approval_broker::{ApprovalLedger, PendingApproval};
use crate::runtime::dispatch::ParkedAskUserReply;
use crate::runtime::turn_executor::TurnInput;
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

impl ApprovalLedger {
    /// Atomically consume a parked `ask_user` prompt matching `(session_id, call_id, expected_ms)`
    /// only when no live inline waiter exists for it. Never consumes `tool_approval` entries.
    pub fn take_pending_ask_user_at(
        &self,
        session_id: &str,
        call_id: &str,
        expected_ms: i64,
    ) -> Option<PendingApproval> {
        let item = {
            let mut guard = self.inner.write().ok()?;
            let key = (session_id.to_string(), call_id.to_string());
            if guard.waiters.contains_key(&key) {
                return None;
            }
            let matches = guard.pending.get(&key).is_some_and(|p| {
                p.kind == "ask_user" && p.tool_name == "ask_user" && p.created_at_ms == expected_ms
            });
            if !matches {
                return None;
            }
            guard.pending.remove(&key)
        };
        if item.is_some() {
            self.notify_waiter_change();
        }
        item
    }
}

fn parse_ask_user_prompt(raw_arguments: &str, fallback_reason: String) -> (String, Vec<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_arguments) else {
        return (fallback_reason, Vec::new());
    };
    let question = val
        .get("question")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(fallback_reason);
    let options = val
        .get("options")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (question, options)
}

impl HarnessRuntime {
    /// Return pending approvals for `session_id`, hydrating unresolved parked
    /// `AWAITING_HUMAN` tool calls from durable `SessionLog` after a host restart.
    pub async fn list_pending_approvals_durable(&self, session_id: &str) -> Vec<PendingApproval> {
        let live = self.approvals.list_pending(session_id);
        if !live.is_empty() {
            return live;
        }
        self.hydrate_pending_approvals(session_id).await
    }

    pub(crate) async fn take_pending_durable(
        &self,
        session_id: &str,
        call_id: &str,
    ) -> Option<PendingApproval> {
        if let Some(item) = self.approvals.take_pending(session_id, call_id) {
            return Some(item);
        }
        let _ = self.hydrate_pending_approvals(session_id).await;
        self.approvals.take_pending(session_id, call_id)
    }

    pub(crate) async fn take_pending_ask_user_durable_at(
        &self,
        session_id: &str,
        call_id: &str,
        expected_ms: i64,
    ) -> Option<PendingApproval> {
        if let Some(item) =
            self.approvals
                .take_pending_ask_user_at(session_id, call_id, expected_ms)
        {
            return Some(item);
        }
        let _ = self.hydrate_pending_approvals(session_id).await;
        self.approvals
            .take_pending_ask_user_at(session_id, call_id, expected_ms)
    }

    fn can_resume_parked_ask_user(session: &SessionLog, expected_turn: u32, call_id: &str) -> bool {
        if super::SupervisionPause::blocks_idle_wakeup(session) {
            return false;
        }
        let expected_producer = format!("hitl_resolution|answer|{call_id}|ask_user");
        let events = session.events();
        let mut last_turn_start: Option<(u32, usize)> = None;
        let mut last_turn_end: Option<(u32, TurnEndReason)> = None;
        for (idx, ev) in events.iter().enumerate() {
            match &ev.payload {
                SessionEventPayload::UserMessage {
                    source: MessageSource::Injected { producer, .. },
                    ..
                } if producer == &expected_producer => return false,
                SessionEventPayload::TurnStart { turn } => {
                    last_turn_start = Some((*turn, idx));
                    last_turn_end = None;
                }
                SessionEventPayload::TurnEnd { turn, reason } => {
                    last_turn_end = Some((*turn, *reason));
                }
                _ => {}
            }
        }
        let Some((turn, start_idx)) = last_turn_start else {
            return false;
        };
        if turn != expected_turn
            || last_turn_end != Some((expected_turn, TurnEndReason::AwaitingHuman))
        {
            return false;
        }
        let mut calls: BTreeMap<&str, &str> = BTreeMap::new();
        let mut waiting: BTreeMap<&str, &str> = BTreeMap::new();
        for ev in &events[start_idx..] {
            match &ev.payload {
                SessionEventPayload::ToolCall { call_id, name, .. } => {
                    calls.insert(call_id.as_str(), name.as_str());
                }
                SessionEventPayload::ToolResult { call_id, error, .. } => {
                    if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                        return false;
                    }
                    let is_hitl = error.as_ref().is_some_and(|e| {
                        e.code == "AWAITING_HUMAN" || e.code == "APPROVAL_REQUIRED"
                    });
                    if is_hitl {
                        if let Some(&tool_name) = calls.get(call_id.as_str()) {
                            waiting.insert(call_id.as_str(), tool_name);
                        }
                    } else {
                        waiting.remove(call_id.as_str());
                    }
                }
                _ => {}
            }
        }
        waiting.get(call_id) == Some(&"ask_user")
            && waiting.values().all(|&tool_name| tool_name == "ask_user")
    }

    /// Resume a parked or post-restart ordinary `ask_user` prompt in a normal new turn
    /// within the same session, strictly fenced by tenant, session creation timestamp,
    /// expected turn, `AwaitingHuman` end reason, absence of `TOOL_OUTCOME_UNKNOWN` or
    /// unresolved `tool_approval` calls in that turn, single-consumption check, and
    /// `InputFence`. Never executes or replays any protected or unknown tool.
    pub async fn resume_parked_ask_user_for_tenant(
        &self,
        reply: ParkedAskUserReply<'_>,
        mut operation: super::InputFence<'_>,
    ) -> CoreResult<Option<LoopTurnResult>> {
        let ParkedAskUserReply {
            session_id,
            expected_tenant,
            call_id,
            expected_turn,
            expected_approval_ms,
            text,
        } = reply;
        if expected_turn == 0 || !(operation.authorized)() {
            return Ok(None);
        }
        let Ok(header) = self
            .verify_session_tenant(session_id, expected_tenant)
            .await
        else {
            return Ok(None);
        };
        if header.created_at_ms != operation.session_created_at_ms {
            return Ok(None);
        }
        let norm_expected = normalize_tenant_id(expected_tenant);
        let (slot, turn_guard) = loop {
            if let Some(existing_slot) = self.actors.get_existing(session_id).await {
                let mut slot_rx = existing_slot.subscribe_inbox_state();
                let st = *slot_rx.borrow_and_update();
                if st.deleted || existing_slot.active_tenant_mismatch(&norm_expected) {
                    return Ok(None);
                }
                if st.turn_running {
                    let active_turn = existing_slot.active_turn_number.load(Ordering::SeqCst);
                    if active_turn != expected_turn
                        || !self.approvals.has_pending(session_id, call_id)
                        || self.approvals.has_waiter(session_id, call_id)
                    {
                        return Ok(None);
                    }
                    if slot_rx.changed().await.is_err() {
                        return Ok(None);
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
                if slot_rx.changed().await.is_err() {
                    return Ok(None);
                }
            } else {
                let slot = self.actors.slot_for(session_id).await;
                if let Some(guard) = SessionSlot::try_lock_slot(&slot) {
                    if self.actors.is_current_slot(session_id, &slot).await {
                        slot.touch();
                        break (slot, guard);
                    }
                    drop(guard);
                }
            }
        };

        let Ok(header) = self
            .verify_session_tenant(session_id, expected_tenant)
            .await
        else {
            return Ok(None);
        };
        if header.created_at_ms != operation.session_created_at_ms || !(operation.authorized)() {
            return Ok(None);
        }

        let session = self.load_session(session_id).await?;
        if !Self::can_resume_parked_ask_user(&session, expected_turn, call_id) {
            return Ok(None);
        }

        // Verify model availability and plugin admission before consuming the pending prompt.
        let _ = self.turn_model()?;
        if operation.admission.is_none() {
            operation.admission = self.reserve_plugin_input()?;
        }

        let Some(pending) = self
            .take_pending_ask_user_durable_at(session_id, call_id, expected_approval_ms)
            .await
        else {
            return Ok(None);
        };

        let ttl_ms = i64::try_from(self.config.approval_ttl_ms).unwrap_or(i64::MAX);
        if ttl_ms > 0
            && pending.created_at_ms > 1_000_000_000_000
            && chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(pending.created_at_ms)
                >= ttl_ms
        {
            self.broadcast_approval_resolved(session_id, expected_tenant)
                .await;
            return Ok(None);
        }

        self.broadcast_approval_resolved(session_id, expected_tenant)
            .await;

        let continuation = format!("[Human Answer to '{}'] {}", pending.reason, text);
        let source = MessageSource::injected(format!(
            "hitl_resolution|answer|{}|{}",
            pending.call_id, pending.tool_name
        ));
        self.execute_turn_with_post_unlock_drain(
            TurnInput {
                session_id,
                expected_tenant: Some(expected_tenant),
                prompt: &continuation,
                operation: Some(operation),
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
        .map(Some)
    }

    /// Reconstruct unresolved `AWAITING_HUMAN` / `APPROVAL_REQUIRED` tool calls
    /// from the latest turn in `SessionLog` and record them into `ApprovalLedger`.
    pub(crate) async fn hydrate_pending_approvals(&self, session_id: &str) -> Vec<PendingApproval> {
        let Ok(session) = self.load_session(session_id).await else {
            return Vec::new();
        };
        let events = session.events();
        let mut last_turn_start_idx: Option<usize> = None;
        let mut last_turn_end_reason: Option<TurnEndReason> = None;
        for (idx, ev) in events.iter().enumerate() {
            match &ev.payload {
                SessionEventPayload::TurnStart { .. } => {
                    last_turn_start_idx = Some(idx);
                    last_turn_end_reason = None;
                }
                SessionEventPayload::TurnEnd { reason, .. } => {
                    last_turn_end_reason = Some(*reason);
                }
                _ => {}
            }
        }
        if last_turn_end_reason != Some(TurnEndReason::AwaitingHuman) {
            return Vec::new();
        }
        let start_idx = last_turn_start_idx.unwrap_or(0);
        let mut calls: BTreeMap<String, (String, String, u64)> = BTreeMap::new();
        let mut waiting: BTreeMap<String, (String, u64)> = BTreeMap::new();
        for ev in &events[start_idx..] {
            match &ev.payload {
                SessionEventPayload::ToolCall {
                    call_id,
                    name,
                    raw_arguments,
                    ..
                } => {
                    calls.insert(
                        call_id.clone(),
                        (name.clone(), raw_arguments.clone(), ev.timestamp_ms),
                    );
                }
                SessionEventPayload::ToolResult {
                    call_id,
                    error,
                    content,
                    ..
                } => {
                    let is_hitl = error.as_ref().is_some_and(|e| {
                        e.code == "AWAITING_HUMAN" || e.code == "APPROVAL_REQUIRED"
                    });
                    if is_hitl {
                        let reason = error
                            .as_ref()
                            .and_then(|e| e.reason.clone())
                            .or_else(|| {
                                content.iter().find_map(|b| match b {
                                    agistack_core::agent::session::ContentBlock::Text { text } => {
                                        Some(text.clone())
                                    }
                                    _ => None,
                                })
                            })
                            .unwrap_or_else(|| "Approval required before executing tool".into());
                        waiting.insert(call_id.clone(), (reason, ev.timestamp_ms));
                    } else {
                        waiting.remove(call_id);
                    }
                }
                _ => {}
            }
        }

        let mut recovered = Vec::new();
        for (call_id, (reason, ts_ms)) in waiting {
            let Some((tool_name, raw_arguments, call_ts)) = calls.get(&call_id) else {
                continue;
            };
            let is_ask_user = tool_name == "ask_user";
            let kind = if is_ask_user {
                "ask_user".to_string()
            } else {
                "tool_approval".to_string()
            };
            let (reason, options) = if is_ask_user {
                parse_ask_user_prompt(raw_arguments, reason)
            } else {
                (reason, Vec::new())
            };
            let item = PendingApproval {
                call_id: call_id.clone(),
                session_id: session_id.to_string(),
                tool_name: tool_name.clone(),
                kind,
                reason,
                raw_arguments: raw_arguments.clone(),
                options,
                created_at_ms: i64::try_from((*call_ts).max(ts_ms)).unwrap_or(0),
            };
            self.approvals.record_pending(item.clone());
            recovered.push(item);
        }
        recovered
    }

    /// Execute a parked / post-restart approved tool call directly through the
    /// active tool host so its side effects complete before the continuation LLM turn.
    pub(crate) async fn execute_approved_pending_tool(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        pending: &PendingApproval,
    ) -> Option<String> {
        if pending.kind == "ask_user" {
            return None;
        }
        let bus = self.event_bus.as_ref()?;
        let header = match expected_tenant {
            Some(tenant) => self.verify_session_tenant(session_id, tenant).await.ok(),
            None => self
                .persistence
                .read_header(session_id)
                .await
                .ok()
                .flatten(),
        };
        let session_tenant_id = header
            .as_ref()
            .map(|h| normalize_tenant_id(&h.tenant_id))
            .unwrap_or_else(|| "default".to_string());
        let header_ws = header.as_ref().and_then(|h| h.workspace_root.as_deref());
        let ws_binding = header.as_ref().and_then(|h| h.workspace_binding.as_ref());
        let pinned = self
            .load_session(session_id)
            .await
            .ok()
            .and_then(|s| s.fold_workspace_root(header_ws).map(str::to_owned));
        let roots = self
            .resolve_turn_workspace(&session_tenant_id, pinned.as_deref(), ws_binding)
            .await
            .ok()
            .unwrap_or_default();
        let effective_ws = roots.first().map(|p| p.to_string_lossy().into_owned());
        let workspace_snapshot = if ws_binding.is_some() {
            agistack_workspace_policy::workspace_snapshot_digest(&roots)
                .ok()
                .map(|d| format!("bound:{d}"))
        } else if pinned.is_none() && !roots.is_empty() {
            agistack_workspace_policy::workspace_snapshot_digest(&roots).ok()
        } else {
            None
        };
        let tool_principal = session_tool_principal(&session_tenant_id, session_id);
        let host = EventBusToolHost::discover_with_spawn_allowed(
            session_id,
            bus.clone(),
            tool_principal,
            false,
        )
        .await
        .with_workspace_root(effective_ws)
        .with_workspace_snapshot(workspace_snapshot)
        .with_workspace_binding(ws_binding.cloned().map(Arc::new));
        if !host.can_dispatch(&pending.tool_name) {
            return None;
        }
        let result = host.call(&pending.tool_name, &pending.raw_arguments).await;
        match result {
            Ok(out) => Some(out),
            Err(err) => Some(format!("Tool execution error: {err}")),
        }
    }
}
