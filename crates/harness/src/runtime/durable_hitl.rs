//! Durable HITL hydration from `SessionLog` across host restarts and direct
//! re-execution of approved parked tool calls on resume.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::agent::session::{SessionEventPayload, TurnEndReason};
use agistack_core::ports::ToolHost;

use crate::event_bridge::{session_tool_principal, EventBusToolHost};
use crate::runtime::approval_broker::PendingApproval;
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;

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
            let kind = if tool_name == "ask_user" {
                "ask_user".to_string()
            } else {
                "tool_approval".to_string()
            };
            let item = PendingApproval {
                call_id: call_id.clone(),
                session_id: session_id.to_string(),
                tool_name: tool_name.clone(),
                kind,
                reason,
                raw_arguments: raw_arguments.clone(),
                options: Vec::new(),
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
