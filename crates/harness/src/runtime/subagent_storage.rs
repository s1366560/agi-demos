//! Subagent runner bridge (`WeakHarnessSubagentRunner`), child storage setup,
//! and two-phase parent `SubagentSettled` receipt delivery.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionEventPayload, SessionHeader,
    SessionLog, SessionWorkspaceBinding, TurnEndReason,
};
use agistack_core::agent::subagent::{
    SubagentCapabilities, SubagentMode, SubagentProvider, SubagentRecord, SubagentRecordSummary,
    SubagentSettledEvent, SubagentStatus,
};
use agistack_core::ports::{CoreError, CoreResult};
use async_trait::async_trait;
use futures::FutureExt;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::runtime::actor_registry::ActiveSpawnPolicy;
use crate::runtime::turn_executor::TurnInput;
use crate::runtime::HarnessRuntime;
use crate::session_ops::normalize_tenant_id;
use crate::subagent_tools::{SubagentRunnerPort, SubagentSpawnOutcome, SubagentSpawnRequest};

mod pause;
mod recovery;
pub(super) use recovery::previous_spawn;

pub(crate) struct WeakHarnessSubagentRunner {
    pub runtime: Weak<HarnessRuntime>,
    pub expected_tenant: Option<String>,
}

#[async_trait]
impl SubagentRunnerPort for WeakHarnessSubagentRunner {
    async fn spawn_child(
        &self,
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
        self.spawn_child_with_spec(req).await
    }

    async fn spawn_child_with_spec(
        &self,
        req: SubagentSpawnRequest,
    ) -> CoreResult<SubagentSpawnOutcome> {
        let rt = self
            .runtime
            .upgrade()
            .ok_or_else(|| CoreError::Tool("harness runtime dropped".into()))?;
        rt.spawn_subagent_managed(req, self.expected_tenant.as_deref())
            .await
    }

    async fn wait_child(
        &self,
        parent_session_id: &str,
        target: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<SubagentSettledEvent> {
        let rt = self
            .runtime
            .upgrade()
            .ok_or_else(|| CoreError::Tool("harness runtime dropped".into()))?;
        rt.wait_subagent_for_tenant(
            parent_session_id,
            target,
            cancel,
            self.expected_tenant.as_deref(),
        )
        .await
    }

    async fn list_children(
        &self,
        parent_session_id: &str,
    ) -> CoreResult<Vec<SubagentRecordSummary>> {
        let rt = self
            .runtime
            .upgrade()
            .ok_or_else(|| CoreError::Tool("harness runtime dropped".into()))?;
        rt.list_subagents_durable_with_pauses(parent_session_id, self.expected_tenant.as_deref())
            .await
    }

    async fn cancel_child(&self, parent_session_id: &str, target: &str) -> CoreResult<Vec<String>> {
        let rt = self
            .runtime
            .upgrade()
            .ok_or_else(|| CoreError::Tool("harness runtime dropped".into()))?;
        rt.cancel_subagent_for_tenant(parent_session_id, target, self.expected_tenant.as_deref())
            .await
    }
}

pub(crate) struct ChildStorageInit<'a> {
    pub parent_session_id: &'a str,
    pub child_session_id: &'a str,
    pub parent_log: &'a SessionLog,
    pub mode: SubagentMode,
    pub expected_tenant: Option<&'a str>,
    pub child_expected_tenant: Option<&'a str>,
    pub resolved_preset: &'a str,
    pub prompt: &'a str,
    pub inherited_workspace: Option<&'a str>,
    pub workspace_binding: Option<&'a SessionWorkspaceBinding>,
}

pub(crate) async fn prepare_child_storage(
    runtime: &Arc<HarnessRuntime>,
    init: ChildStorageInit<'_>,
) -> CoreResult<usize> {
    let ChildStorageInit {
        parent_session_id,
        child_session_id,
        parent_log,
        mode,
        expected_tenant,
        child_expected_tenant,
        resolved_preset,
        prompt,
        inherited_workspace,
        workspace_binding,
    } = init;
    let last_closed = if mode == SubagentMode::Fork {
        parent_log
            .events()
            .iter()
            .rposition(|ev| matches!(ev.payload, SessionEventPayload::TurnEnd { .. }))
            .map(|idx| idx as u64)
    } else {
        None
    };

    if let Some(boundary) = last_closed {
        let mut child_log = runtime
            .fork_session_at_inner(
                parent_session_id,
                child_session_id,
                Some(boundary),
                child_expected_tenant,
            )
            .await?;
        if let Some(ws) = inherited_workspace.map(str::trim).filter(|s| !s.is_empty()) {
            if child_log.fold_workspace_root(None) != Some(ws) {
                let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                let ev = child_log.append(
                    SessionEventPayload::WorkspaceRootChanged {
                        workspace_root: ws.to_string(),
                    },
                    now_ms,
                    None,
                    vec![],
                    "harness-v2",
                    false,
                )?;
                if let Some(tenant) = child_expected_tenant {
                    runtime
                        .persistence
                        .append_events_for_tenant(
                            child_session_id,
                            tenant,
                            std::slice::from_ref(&ev),
                        )
                        .await?;
                } else {
                    runtime
                        .persistence
                        .append_events(child_session_id, std::slice::from_ref(&ev))
                        .await?;
                }
            }
            runtime.observe_session_workspace(child_session_id, ws, workspace_binding);
        }
        return Ok(child_log.inherited_event_count() as usize);
    }

    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    if let Some(exp) = expected_tenant {
        let parent = runtime
            .verify_session_tenant(parent_session_id, exp)
            .await?;
        let child_header = SessionHeader {
            visibility: parent.visibility,
            session_id: child_session_id.to_string(),
            tenant_id: normalize_tenant_id(exp),
            format_version: 3,
            parent_session_id: Some(parent_session_id.to_string()),
            inherited_event_count: 0,
            agent_preset: Some(resolved_preset.to_string()),
            title: Some(prompt.chars().take(80).collect()),
            workspace_root: inherited_workspace.map(str::to_string),
            workspace_binding: workspace_binding.cloned(),
            pinned: false,
            archived: false,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        if !runtime
            .persistence
            .create_header_if_absent(&child_header)
            .await?
        {
            return Err(CoreError::Storage(format!(
                "session_id '{child_session_id}' already exists"
            )));
        }
    } else {
        let parent_tenant = child_expected_tenant
            .map(str::to_string)
            .unwrap_or_else(|| "default".to_string());
        runtime
            .persistence
            .write_header(&SessionHeader {
                visibility: runtime
                    .persistence
                    .read_header(parent_session_id)
                    .await?
                    .map(|h| h.visibility)
                    .unwrap_or_default(),
                session_id: child_session_id.to_string(),
                tenant_id: parent_tenant,
                format_version: 3,
                parent_session_id: Some(parent_session_id.to_string()),
                inherited_event_count: 0,
                agent_preset: Some(resolved_preset.to_string()),
                title: Some(prompt.chars().take(80).collect()),
                workspace_root: inherited_workspace.map(str::to_string),
                workspace_binding: workspace_binding.cloned(),
                pinned: false,
                archived: false,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .await?;
    }
    if let Some(ws) = inherited_workspace.map(str::trim).filter(|s| !s.is_empty()) {
        runtime.observe_session_workspace(child_session_id, ws, workspace_binding);
    }
    Ok(0)
}

/// Two-phase parent receipt delivery: pushes `SubagentSettled` into parent's lock-free
/// `SessionInbox`, then runs Dekker-safe `drain_or_wait_pushed_item` so idle parents
/// persist durably to storage BEFORE `wait_subagent` wakes, while busy parents holding
/// `slot.lock` (e.g. inside `wait_subagent` / `spawn_subagent(wait: true)`) break
/// immediately without deadlock and drain at the next step / post-turn boundary.
pub(crate) async fn deliver_parent_receipt(
    runtime: &HarnessRuntime,
    parent_session_id: &str,
    expected_tenant: Option<&str>,
    settled: &SubagentSettledEvent,
) {
    deliver_parent_receipt_with_wakeup(
        runtime,
        parent_session_id,
        expected_tenant,
        settled,
        runtime.config.auto_wakeup_on_subagent_settle,
    )
    .await;
}

/// Two-phase parent receipt delivery with optional automatic idle-parent wakeup
/// so background subagent completions/errors proactively notify idle coordinators.
pub(crate) async fn deliver_parent_receipt_with_wakeup(
    runtime: &HarnessRuntime,
    parent_session_id: &str,
    expected_tenant: Option<&str>,
    settled: &SubagentSettledEvent,
    auto_wakeup: bool,
) {
    let resolved_tenant = if let Some(exp) = expected_tenant {
        if runtime
            .verify_session_tenant(parent_session_id, exp)
            .await
            .is_err()
        {
            return;
        }
        normalize_tenant_id(exp)
    } else {
        match runtime.persistence.read_header(parent_session_id).await {
            Ok(Some(hdr)) => normalize_tenant_id(&hdr.tenant_id),
            Ok(None) => {
                let exists = runtime
                    .actors
                    .get_existing(parent_session_id)
                    .await
                    .is_some()
                    || !runtime
                        .persistence
                        .load_events(parent_session_id)
                        .await
                        .unwrap_or_default()
                        .is_empty();
                if !exists {
                    return;
                }
                "default".to_string()
            }
            Err(_) => return,
        }
    };

    let auto_wakeup = auto_wakeup && !settled.waiting();
    let receipt = if settled.waiting() {
        let Some(notice) = pause::notice(runtime, parent_session_id, &resolved_tenant, settled)
        else {
            return;
        };
        notice
    } else {
        QueuedInput {
            message_id: format!(
                "sub-settled-v2:{}",
                serde_json::json!([
                    settled.child_session_id,
                    settled.path,
                    settled.parent_path,
                    settled.failed
                ])
            ),
            content: vec![ContentBlock::Text {
                text: settled.summary.clone(),
            }],
            source: MessageSource::SubagentSettled {
                sender_session_id: settled.child_session_id.clone(),
                summary: settled.summary.clone(),
                stop_reason: settled.stop_reason.clone(),
            },
        }
    };

    let slot = runtime.actors.slot_for(parent_session_id).await;
    if slot.is_deleted() || slot.active_tenant_mismatch(&resolved_tenant) {
        return;
    }
    let state_rx = slot.inbox_state_tx.subscribe();
    let target = if auto_wakeup {
        InboxTarget::NextStep
    } else {
        InboxTarget::NextTurn
    };
    let my_seq = slot
        .inbox
        .push(target, receipt, Some(resolved_tenant.clone()));
    std::sync::atomic::fence(Ordering::SeqCst);

    let had_next_step = runtime
        .drain_or_wait_pushed_item(
            &slot,
            parent_session_id,
            expected_tenant,
            &resolved_tenant,
            (target, my_seq),
            state_rx,
        )
        .await
        .unwrap_or(false);

    if (had_next_step || auto_wakeup)
        && !slot.is_deleted()
        && !slot.has_pending_delete_for_tenant(&resolved_tenant)
    {
        runtime.schedule_idle_wakeup(
            &slot,
            parent_session_id,
            expected_tenant.map(normalize_tenant_id),
        );
    }
}

pub(crate) async fn await_settled_watch(
    mut rx: watch::Receiver<Option<SubagentSettledEvent>>,
    cancel: Option<&LoopCancellation>,
) -> CoreResult<SubagentSettledEvent> {
    let token = CancellationToken::new();
    let _guard = cancel.map(|c| {
        let t = token.clone();
        c.on_cancel_guard(move || t.cancel())
    });
    loop {
        if let Some(ev) = rx.borrow().clone() {
            return Ok(ev);
        }
        if token.is_cancelled() {
            return Err(CoreError::Cancelled(
                "TOOL_CANCELLED: wait_subagent cancelled".into(),
            ));
        }
        tokio::select! {
            biased;
            _ = token.cancelled() => {
                return Err(CoreError::Cancelled(
                    "TOOL_CANCELLED: wait_subagent cancelled".into(),
                ));
            }
            changed = rx.changed() => {
                if changed.is_err() {
                    return rx.borrow().clone().ok_or_else(|| {
                        CoreError::Harness("subagent channel closed before settlement".into())
                    });
                }
            }
        }
    }
}

pub(crate) struct ParentSpawnContext {
    pub resolved_preset: String,
    pub child_expected_tenant: Option<String>,
    pub parent_log: SessionLog,
    pub inherited_workspace: Option<String>,
    pub workspace_binding: Option<SessionWorkspaceBinding>,
    pub active_parent_cancel: Option<LoopCancellation>,
    pub active_spawn_policy: Option<ActiveSpawnPolicy>,
    pub parent_max_depth: u32,
}

pub(crate) async fn resolve_parent_spawn_context(
    runtime: &Arc<HarnessRuntime>,
    parent_session_id: &str,
    req: &SubagentSpawnRequest,
    expected_tenant: Option<&str>,
    max_depth: u32,
) -> CoreResult<ParentSpawnContext> {
    let resolved_preset = req
        .preset_id
        .as_deref()
        .and_then(|id| runtime.presets().get(id))
        .or_else(|| runtime.presets().get(&runtime.config.default_preset_id))
        .map(|p| p.id.clone())
        .unwrap_or_else(|| runtime.config.default_preset_id.clone());

    let (parent_header, child_expected_tenant) = if let Some(exp) = expected_tenant {
        let hdr = runtime
            .verify_session_tenant(parent_session_id, exp)
            .await?;
        (Some(hdr), Some(normalize_tenant_id(exp)))
    } else {
        let hdr = runtime.persistence.read_header(parent_session_id).await?;
        let tenant = hdr.as_ref().map(|h| normalize_tenant_id(&h.tenant_id));
        (hdr, tenant)
    };

    let parent_log = runtime.load_session(parent_session_id).await?;
    let inherited_workspace = parent_log
        .fold_workspace_root(
            parent_header
                .as_ref()
                .and_then(|h| h.workspace_root.as_deref()),
        )
        .map(str::to_string)
        .or_else(|| {
            runtime
                .default_workspace_root()
                .map(|p| p.to_string_lossy().into_owned())
        });

    let (active_parent_cancel, active_spawn_policy) =
        if let Some(slot) = runtime.actors.get_existing(parent_session_id).await {
            let (active_tenant, slot_cancel) = slot.active_turn_cancel_snapshot();
            let tenant_ok = match (child_expected_tenant.as_deref(), active_tenant.as_deref()) {
                (Some(exp), Some(active)) => active == exp,
                (Some(_), None) => false,
                (None, _) => true,
            };
            let cancel = if let Some(pc) = req.parent_cancel.clone() {
                Some(pc)
            } else if tenant_ok {
                slot_cancel
            } else {
                None
            };
            let policy = if tenant_ok {
                slot.active_spawn_policy.lock().ok().and_then(|g| *g)
            } else {
                None
            };
            (cancel, policy)
        } else {
            (req.parent_cancel.clone(), None)
        };

    // Enforce parent preset policy fail-closed (never child `req.preset_id`).
    let (parent_can_spawn, parent_max_depth) = if let Some(p) = active_spawn_policy {
        (p.can_spawn, p.max_spawn_depth.min(max_depth))
    } else {
        let parent_preset = parent_header
            .as_ref()
            .and_then(|h| h.agent_preset.as_deref())
            .and_then(|id| runtime.presets().get(id))
            .or_else(|| runtime.presets().get(&runtime.config.default_preset_id));
        match parent_preset {
            Some(p) => (p.can_spawn, p.max_spawn_depth.min(max_depth)),
            None => (true, max_depth),
        }
    };
    if !parent_can_spawn {
        return Err(CoreError::Plan(
            "subagent spawning denied by parent preset (can_spawn=false)".into(),
        ));
    }

    Ok(ParentSpawnContext {
        resolved_preset,
        child_expected_tenant,
        parent_log,
        inherited_workspace,
        workspace_binding: parent_header.and_then(|h| h.workspace_binding),
        active_parent_cancel,
        active_spawn_policy,
        parent_max_depth,
    })
}

pub(crate) struct ChildExecSpec {
    pub external_provider: Option<Arc<dyn SubagentProvider>>,
    pub child_session_id: String,
    pub parent_session_id: String,
    pub path: String,
    pub expected_tenant: Option<String>,
    pub preset_id: String,
    pub prompt: String,
    pub depth: u32,
    pub allowed_tools: Vec<String>,
    pub max_steps: u32,
    pub writable_scopes: Vec<String>,
    pub cancel: LoopCancellation,
}

pub(crate) async fn execute_managed_child(
    runtime: &Arc<HarnessRuntime>,
    spec: ChildExecSpec,
) -> (String, String, bool, u32, u32) {
    let exec_fut = async move {
        if let Some(provider) = spec.external_provider {
            let prompt_blocks = vec![ContentBlock::Text {
                text: spec.prompt.clone(),
            }];
            let caps = SubagentCapabilities {
                allowed_tools: spec.allowed_tools,
                max_steps: spec.max_steps,
                writable_scopes: spec.writable_scopes,
            };
            match provider
                .run_external_cancellable(
                    &spec.child_session_id,
                    &prompt_blocks,
                    &caps,
                    Some(&spec.cancel),
                )
                .await
            {
                Ok((summary, stop_reason)) => (summary, stop_reason, false, 1u32, 1u32),
                Err(err) => {
                    let stop = if err.is_cancelled() {
                        "aborted"
                    } else {
                        "provider_error"
                    };
                    let summary = if err.is_cancelled() {
                        "External subagent cancellation requested"
                    } else {
                        "External subagent result unconfirmed; verify before retrying"
                    };
                    (summary.into(), stop.to_string(), true, 1u32, 0u32)
                }
            }
        } else {
            // The server-assigned child id is also its single managed operation
            // id. This binds an agent message, never an end-user identity.
            let Ok(Some(header)) = runtime
                .persistence
                .read_header(&spec.child_session_id)
                .await
            else {
                return (
                    "Child session unavailable".into(),
                    "error".into(),
                    true,
                    0,
                    0,
                );
            };
            if header.parent_session_id.as_deref() != Some(spec.parent_session_id.as_str()) {
                return ("Child session changed".into(), "error".into(), true, 0, 0);
            }
            let authorized = || !spec.cancel.is_cancelled();
            match runtime
                .run_managed_child_turn(
                    TurnInput {
                        session_id: &spec.child_session_id,
                        expected_tenant: spec.expected_tenant.as_deref(),
                        prompt: &spec.prompt,
                        operation: Some(super::InputFence {
                            operation_attempt: None,
                            sender: None,
                            admission: None,
                            message_id: &spec.child_session_id,
                            session_created_at_ms: header.created_at_ms,
                            authorized: &authorized,
                        }),
                        resume: None,
                        enqueue_user_prompt: true,
                        preset_id: Some(&spec.preset_id),
                        attachment_ids: &[],
                        depth: spec.depth,
                        source: MessageSource::AgentMessage {
                            sender_session_id: spec.parent_session_id.clone(),
                        },
                        allowed_tools_override: (!spec.allowed_tools.is_empty())
                            .then_some(spec.allowed_tools),
                        system_prompt_override: None,
                        max_steps_override: (spec.max_steps > 0).then_some(spec.max_steps),
                    },
                    spec.cancel.clone(),
                )
                .await
            {
                Ok(res) => {
                    if res.reason == TurnEndReason::AwaitingHuman {
                        let reason = pause::reason(runtime, &spec.child_session_id).await;
                        return (
                            String::new(),
                            reason.into(),
                            false,
                            res.turn,
                            res.steps_executed,
                        );
                    }
                    let failed = res.reason != TurnEndReason::Completed;
                    let summary = res
                        .final_text
                        .unwrap_or_else(|| format!("subagent {} finished", spec.path));
                    let stop = turn_end_reason_str(res.reason).to_string();
                    (summary, stop, failed, res.turn, res.steps_executed)
                }
                Err(err) => {
                    let stop = if err.is_cancelled() {
                        "aborted"
                    } else {
                        "error"
                    };
                    (err.to_string(), stop.to_string(), true, 1u32, 0u32)
                }
            }
        }
    };

    match AssertUnwindSafe(exec_fut).catch_unwind().await {
        Ok(tuple) => tuple,
        Err(_) => (
            "subagent task panicked".to_string(),
            "panic".to_string(),
            true,
            1,
            0,
        ),
    }
}

pub(crate) fn settled_event_from_record(rec: &SubagentRecord) -> SubagentSettledEvent {
    SubagentSettledEvent {
        path: rec.path.clone(),
        child_session_id: rec.child_session_id.clone(),
        parent_path: rec.parent_path.clone(),
        summary: rec.summary.clone().unwrap_or_default(),
        stop_reason: rec
            .stop_reason
            .clone()
            .unwrap_or_else(|| "completed".to_string()),
        failed: rec.status == SubagentStatus::Failed,
    }
}

pub(crate) async fn delete_orphan_child_session(
    runtime: &HarnessRuntime,
    child_session_id: &str,
    tenant_scoped: bool,
    caller_tenant: &str,
) {
    let _ = if tenant_scoped {
        runtime
            .persistence
            .delete_session_for_tenant(child_session_id, caller_tenant)
            .await
    } else {
        runtime.persistence.delete_session(child_session_id).await
    };
}

pub(crate) fn active_spawn_outcome(
    child_session_id: String,
    path: String,
    preset_id: String,
) -> SubagentSpawnOutcome {
    SubagentSpawnOutcome {
        child_session_id,
        path,
        status: "active".into(),
        preset_id,
        turn: 0,
        steps_executed: 0,
        reason: "running".into(),
        final_text: None,
    }
}

pub(crate) fn settled_spawn_outcome(
    child_session_id: String,
    path: String,
    preset_id: String,
    turn: u32,
    steps_executed: u32,
    settled: SubagentSettledEvent,
) -> SubagentSpawnOutcome {
    SubagentSpawnOutcome {
        child_session_id,
        path,
        status: match (settled.failed, settled.stop_reason.as_str()) {
            _ if settled.waiting() => "awaiting_human",
            (true, "provider_error") => "unknown",
            (true, _) => "failed",
            (false, _) => "settled",
        }
        .into(),
        preset_id,
        turn,
        steps_executed,
        final_text: (!settled.waiting()).then_some(settled.summary),
        reason: settled.stop_reason,
    }
}

pub(crate) fn turn_end_reason_str(reason: TurnEndReason) -> &'static str {
    match reason {
        TurnEndReason::Completed => "completed",
        TurnEndReason::Aborted => "aborted",
        TurnEndReason::Error => "error",
        TurnEndReason::MaxSteps => "max_steps",
        TurnEndReason::Refusal => "refusal",
        TurnEndReason::AwaitingHuman => "awaiting_human",
    }
}

impl HarnessRuntime {
    async fn parent_owned_by(&self, parent: &str, target: Option<&str>) -> CoreResult<bool> {
        let Some(exp) = target else {
            return Ok(true);
        };
        let hdr = self.persistence.read_header(parent).await?;
        Ok(hdr.is_some_and(|h| normalize_tenant_id(&h.tenant_id) == exp))
    }

    /// Combine live subagents, reconciled durable pauses, and persisted child lineage.
    pub async fn list_subagents_durable_with_pauses(
        &self,
        parent: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Vec<SubagentRecordSummary>> {
        let mut items = self.list_subagents_with_pauses(parent, tenant).await?;
        let target = tenant.map(normalize_tenant_id);
        if !self.parent_owned_by(parent, target.as_deref()).await? {
            return Ok(Vec::new());
        }
        let mut seen: std::collections::BTreeSet<String> =
            items.iter().map(|r| r.child_session_id.clone()).collect();
        let durable = self.list_subagents_for_tenant_durable(parent, tenant).await;
        if !self.parent_owned_by(parent, target.as_deref()).await? {
            return Ok(Vec::new());
        }
        for rec in durable {
            if seen.insert(rec.child_session_id.clone()) {
                items.push(rec);
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod pause_tests;
