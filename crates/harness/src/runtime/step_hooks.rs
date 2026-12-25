//! Per-step dynamic EventBus `ToolStepProvider` (`DynamicEventBusToolStepProvider`),
//! delegating `DynamicCompositeToolHost`, and `BroadcastLoopHook`.

use agistack_skills_rules_contracts::{SKILL_INVOCATION_PRODUCER, SKILL_TOOL};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use agistack_core::agent::compaction_seam::SyncedSessionJournal;
use agistack_core::agent::loop_driver::{
    LoopCancellation, LoopHookPort, PreStepAdmission, StepErrorRecovery, ToolStepProvider,
};
use agistack_core::agent::projections::{
    enqueue_session_input, AssistantStreamFrame, SessionProjectionRegistry,
    SessionProjectionsSnapshot,
};
use agistack_core::agent::ptc::{record_ptc_dispatches, PtcRuntimePort};
use agistack_core::agent::session::{
    InboxTarget, MessageSource, QueuedInput, SessionEventPayload, SessionLog,
    SessionPersistencePort, SessionWorkspaceBinding,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolRiskMetadata, ToolStep};
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EventEnvelope, HostEventBus, PrincipalContext};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex};

use crate::attachments::SessionQueryTools;
use crate::composite_tools::CompositeToolHost;
use crate::event_bridge::{with_binding, EventBusToolHost};
use crate::event_contracts::TOPIC_AGENT_PRE_STEP;
use crate::fs_observation::FsObservationPolicy;
use crate::runtime::actor_registry::{InboxSyncState, SessionInbox};
use crate::runtime::approval_broker::ApprovalLedger;
use crate::runtime::durable_inbox::{
    DurableInboxPort, PendingDurableAcks, PendingLaneMarks, PendingRequeueItems,
};
use crate::runtime::prompt_assembler::SystemPromptAssembler;
use crate::runtime_types::HarnessEvent;
use crate::subagent_tools::CoordinationTools;

#[derive(Debug, Default)]
struct SessionSkillState {
    injected_history: BTreeMap<String, Value>,
    active_skills: Vec<String>,
    active_skills_compacted: Vec<String>,
    all_activated_skills: Vec<String>,
}

fn collect_session_skill_state(session: &SessionLog) -> SessionSkillState {
    let mut skill_call_names: BTreeMap<String, String> = BTreeMap::new();
    let mut all_activated: BTreeSet<String> = BTreeSet::new();

    for ev in session.iter_events() {
        match &ev.payload {
            SessionEventPayload::AssistantMessage { tool_calls, .. } => {
                for call in tool_calls {
                    if call.name == SKILL_TOOL {
                        if let Ok(args) = serde_json::from_str::<Value>(&call.raw_arguments) {
                            if let Some(name) = args
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                skill_call_names.insert(call.call_id.clone(), name.to_string());
                            }
                        }
                    }
                }
            }
            SessionEventPayload::ToolResult {
                call_id,
                is_error: false,
                ..
            } => {
                if let Some(name) = skill_call_names.get(call_id) {
                    all_activated.insert(name.clone());
                }
            }
            SessionEventPayload::UserMessage {
                source:
                    MessageSource::Injected {
                        producer, metadata, ..
                    },
                ..
            } if producer == SKILL_INVOCATION_PRODUCER => {
                if let Some(name) = metadata
                    .as_ref()
                    .and_then(|m| m.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    all_activated.insert(name.to_string());
                }
            }
            _ => {}
        }
    }

    let mut injected_history = BTreeMap::new();
    let mut surface_active: BTreeSet<String> = BTreeSet::new();
    for &seq in session.surface().nodes() {
        let Some(ev) = session.event(seq) else {
            continue;
        };
        match &ev.payload {
            SessionEventPayload::UserMessage {
                source:
                    MessageSource::Injected {
                        producer,
                        form,
                        metadata,
                    },
                ..
            } => {
                if producer == SKILL_INVOCATION_PRODUCER {
                    if let Some(name) = metadata
                        .as_ref()
                        .and_then(|m| m.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        surface_active.insert(name.to_string());
                    }
                }
                injected_history.insert(
                    producer.clone(),
                    json!({
                        "seq": seq,
                        "form": form,
                        "metadata": metadata,
                    }),
                );
            }
            SessionEventPayload::ToolResult {
                call_id,
                is_error: false,
                ..
            } => {
                if let Some(name) = skill_call_names.get(call_id) {
                    surface_active.insert(name.clone());
                }
            }
            _ => {}
        }
    }

    let active_skills_compacted = all_activated.difference(&surface_active).cloned().collect();
    let active_skills = surface_active.into_iter().collect();
    let all_activated_skills = all_activated.into_iter().collect();
    SessionSkillState {
        injected_history,
        active_skills,
        active_skills_compacted,
        all_activated_skills,
    }
}

/// Delegating [`ToolHost`] wrapping the current step's freshly discovered
/// `Arc<CompositeToolHost>` so per-step EventBus tool catalog changes take effect
/// immediately inside `AgentLoopDriver`.
pub(crate) struct DynamicCompositeToolHost {
    upgrade: super::upgrade::TurnUpgrade,
    active_composite: Arc<RwLock<Arc<CompositeToolHost>>>,
    active_event_host: Arc<RwLock<Option<Arc<EventBusToolHost>>>>,
}

impl DynamicCompositeToolHost {
    pub(super) fn new(
        initial: Arc<CompositeToolHost>,
        initial_eb: Option<Arc<EventBusToolHost>>,
        upgrade: super::upgrade::TurnUpgrade,
    ) -> Self {
        Self {
            upgrade,
            active_composite: Arc::new(RwLock::new(initial)),
            active_event_host: Arc::new(RwLock::new(initial_eb)),
        }
    }

    pub fn swap(
        &self,
        composite: Arc<CompositeToolHost>,
        event_host: Option<Arc<EventBusToolHost>>,
    ) {
        if let Ok(mut g) = self.active_composite.write() {
            *g = composite;
        }
        if let Ok(mut g) = self.active_event_host.write() {
            *g = event_host;
        }
    }

    pub fn current(&self) -> Arc<CompositeToolHost> {
        self.active_composite
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }

    pub fn drain_event_bus_session_events(&self) -> Vec<SessionEventPayload> {
        self.active_event_host
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|eb| eb.drain_session_events()))
            .unwrap_or_default()
    }
}

#[async_trait]
impl ToolHost for DynamicCompositeToolHost {
    fn list_tools(&self) -> Vec<String> {
        self.current().list_tools()
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.current().tool_definition(name)
    }

    fn dispatch_provider(&self, name: &str) -> String {
        self.current().dispatch_provider(name)
    }

    fn guarantees_read_only(&self, name: &str) -> bool {
        self.current().guarantees_read_only(name)
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        self.current().tool_risk(name)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.upgrade.check()?;
        crate::runtime::turn_quota::ensure_current_turn_active(None).await?;
        self.current().call(tool, input_json).await
    }

    async fn call_with_content(&self, tool: &str, input_json: &str) -> CoreResult<ToolResult> {
        self.upgrade.check()?;
        crate::runtime::turn_quota::ensure_current_turn_active(None).await?;
        self.current().call_with_content(tool, input_json).await
    }

    async fn call_with_context(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
    ) -> CoreResult<ToolResult> {
        self.upgrade.check()?;
        crate::runtime::turn_quota::ensure_current_turn_active(None).await?;
        self.current()
            .call_with_context(call_id, tool, input_json)
            .await
    }

    async fn call_with_cancel(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        self.upgrade.check()?;
        crate::runtime::turn_quota::ensure_current_turn_active(cancel).await?;
        self.current()
            .call_with_cancel(call_id, tool, input_json, cancel)
            .await
    }
}

/// Per-step [`ToolStepProvider`] re-running `EventBusToolHost::discover` before
/// every model step so newly mounted/toggled plugins refresh dynamically mid-turn.
pub(crate) struct DynamicEventBusToolStepProvider {
    pub session_id: String,
    pub session_tenant_id: String,
    pub tool_principal: PrincipalContext,
    pub effective_workspace_root: Option<String>,
    pub workspace_snapshot: Option<String>,
    pub workspace_binding: Option<Arc<SessionWorkspaceBinding>>,
    pub can_spawn_subagents: bool,
    pub allowed_patterns: Vec<String>,
    pub concurrency_safe_tools: Vec<String>,
    pub event_bus: Option<HostEventBus>,
    pub persistence: Arc<dyn SessionPersistencePort>,
    pub pipeline: Arc<ToolExecutionPipeline>,
    pub spill: Option<Arc<dyn SpillStorePort>>,
    pub ptc: Option<Arc<dyn PtcRuntimePort>>,
    pub fs_observations: FsObservationPolicy,
    pub coordination: Arc<CoordinationTools>,
    pub static_providers: Vec<Arc<dyn ToolHost>>,
    pub dynamic_providers: Arc<RwLock<BTreeMap<String, Arc<dyn ToolHost>>>>,
    pub host_slot: Arc<DynamicCompositeToolHost>,
}

impl DynamicEventBusToolStepProvider {
    async fn build_for_session(
        &self,
        session: &SessionLog,
    ) -> CoreResult<(
        Arc<CompositeToolHost>,
        Option<Arc<EventBusToolHost>>,
        ToolStep,
    )> {
        let mut composite = CompositeToolHost::new(
            &self.session_id,
            session.clone(),
            Arc::clone(&self.pipeline),
        )
        .with_allowed_patterns(self.allowed_patterns.clone());
        let mut safe_names = self.concurrency_safe_tools.clone();

        let mut event_host_arc = None;
        if let Some(bus) = &self.event_bus {
            let skill_state = collect_session_skill_state(session);
            let eb = Box::pin(EventBusToolHost::discover_for_step(
                &self.session_id,
                bus.clone(),
                self.tool_principal.clone(),
                self.can_spawn_subagents,
                &skill_state.all_activated_skills,
            ))
            .await
            .with_workspace_root(self.effective_workspace_root.clone())
            .with_workspace_snapshot(self.workspace_snapshot.clone())
            .with_workspace_binding(self.workspace_binding.clone())
            .with_fs_observations(self.fs_observations.clone());
            for name in eb.concurrency_safe_names() {
                if !safe_names.contains(&name) {
                    safe_names.push(name);
                }
            }
            let arc = Arc::new(eb);
            composite = composite
                .with_event_snapshot(arc.requests.clone(), self.tool_principal.clone())
                .with_provider(Arc::clone(&arc) as Arc<dyn ToolHost>);
            event_host_arc = Some(arc);
        }

        for p in &self.static_providers {
            composite = composite.with_provider(Arc::clone(p));
        }
        if let Ok(guard) = self.dynamic_providers.read() {
            for p in guard.values() {
                composite = composite.with_provider(Arc::clone(p));
            }
        }
        composite = composite
            .with_provider(Arc::new(SessionQueryTools::for_tenant(
                Arc::clone(&self.persistence),
                self.session_tenant_id.clone(),
            )))
            .with_provider(
                self.coordination
                    .for_step(self.event_bus.as_ref(), &self.tool_principal),
            );

        if let Some(spill) = &self.spill {
            composite = composite.with_spill(Arc::clone(spill));
        }
        if let Some(ptc) = &self.ptc {
            composite = composite.with_ptc(Arc::clone(ptc));
        }

        let safe_refs: Vec<&str> = safe_names.iter().map(String::as_str).collect();
        let tool_step = composite.build_tool_step(&safe_refs)?;
        Ok((Arc::new(composite), event_host_arc, tool_step))
    }
}

#[async_trait]
impl ToolStepProvider for DynamicEventBusToolStepProvider {
    async fn before_step_checkpoint(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<bool> {
        self.host_slot
            .upgrade
            .before_step(session, turn, step)
            .await
    }

    async fn resolve_tool_step(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<ToolStep> {
        self.discover_with_cancel(session, turn, step, Some(&self.host_slot.upgrade.cancel))
            .await?
            .ok_or_else(|| CoreError::Cancelled("discovery stopped".into()))
    }

    async fn discover_with_cancel(
        &self,
        session: &SessionLog,
        _turn: u32,
        _step: u32,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<Option<ToolStep>> {
        if let Err(error) = self.host_slot.upgrade.check() {
            return if error.is_cancelled() {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let discovery = self.build_for_session(session);
        let (composite, eb_host, step) = match cancel {
            Some(token) => match token.until_cancelled(discovery).await {
                Some(result) => result?,
                None => return Ok(None),
            },
            None => discovery.await?,
        };
        self.host_slot.swap(composite, eb_host);
        Ok(Some(step))
    }
}

/// Workspace and preset skill-policy metadata passed into `TOPIC_AGENT_PRE_STEP`.
#[derive(Clone, Default)]
pub(crate) struct PreStepContext {
    pub workspace_root: Option<String>,
    pub workspace_snapshot: Option<String>,
    pub workspace_binding: Option<Arc<SessionWorkspaceBinding>>,
    pub preset_id: String,
    pub allowed_skills: Vec<String>,
    pub excluded_skills: Vec<String>,
}

pub(crate) struct BroadcastLoopHook {
    pub fs_effects: FsObservationPolicy,
    pub session_id: String,
    pub tenant_id: Option<String>,
    pub tool_principal: PrincipalContext,
    pub pre_step_ctx: PreStepContext,
    pub tx: broadcast::Sender<HarnessEvent>,
    pub journal: SyncedSessionJournal,
    pub broadcasted_len: Arc<AtomicUsize>,
    pub event_bus: Option<HostEventBus>,
    pub inbox: Arc<SessionInbox>,
    pub inbox_state_tx: watch::Sender<InboxSyncState>,
    pub pending_lane_marks: Arc<PendingLaneMarks>,
    pub durable_inbox: Option<Arc<dyn DurableInboxPort>>,
    pub pending_durable_acks: Arc<PendingDurableAcks>,
    pub pending_requeue: Arc<PendingRequeueItems>,
    pub projections: Arc<Mutex<SessionProjectionRegistry>>,
    pub projection_checkpoints: Option<Arc<dyn ProjectionCheckpointPort>>,
    pub approvals: ApprovalLedger,
    pub host_slot: Arc<DynamicCompositeToolHost>,
    pub coordination: Arc<CoordinationTools>,
}

impl BroadcastLoopHook {
    fn drain_next_step_inbox(&self, session: &mut SessionLog) -> CoreResult<()> {
        if let Some(input) = self.inbox.live.take() {
            let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            enqueue_session_input(session, InboxTarget::NextStep, input, now_ms)?;
        }
        let queued = self
            .inbox
            .drain_target_for_tenant(InboxTarget::NextStep, self.tenant_id.as_deref());
        if queued.is_empty() {
            return Ok(());
        }
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut iter = queued.into_iter();
        while let Some(item) = iter.next() {
            let cloned = item.clone();
            if let Err(err) =
                enqueue_session_input(session, InboxTarget::NextStep, item.input, now_ms)
            {
                self.pending_requeue.record(usize::MAX, cloned);
                for rem in iter {
                    self.pending_requeue.record(usize::MAX, rem);
                }
                return Err(err);
            }
            let threshold = session.events().len();
            self.pending_lane_marks
                .record(threshold, InboxTarget::NextStep, item.seq);
            if let Some(key) = item.durable_key {
                self.pending_durable_acks.record(threshold, key);
            }
            self.pending_requeue.record(threshold, cloned);
        }
        Ok(())
    }

    async fn save_checkpoint_best_effort(&self, session: &SessionLog) {
        let Some(cp_store) = &self.projection_checkpoints else {
            return;
        };
        let cp = {
            let mut reg =
                super::plugin_projections::registry(&self.projections, self.event_bus.as_ref())
                    .await;
            reg.checkpoint(session).ok()
        };
        if let Some(cp) = cp {
            if let Err(err) = cp_store.save_projection_checkpoint(&cp).await {
                tracing::warn!(
                    session_id = %self.session_id,
                    error = %err,
                    "failed to persist projection checkpoint"
                );
            }
        }
    }
}

#[async_trait]
impl LoopHookPort for BroadcastLoopHook {
    fn effect_authority(&self) -> Option<&dyn agistack_core::agent::loop_driver::EffectAuthority> {
        Some(&self.fs_effects)
    }

    fn check_model_attempt(&self) -> CoreResult<()> {
        self.host_slot.upgrade.check()
    }

    async fn on_pre_step(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
        batch: &[QueuedInput],
        tool_step: &ToolStep,
    ) -> CoreResult<PreStepAdmission> {
        let Some(bus) = &self.event_bus else {
            return Ok(PreStepAdmission::enter());
        };
        if !bus.has_interceptors(TOPIC_AGENT_PRE_STEP) {
            return Ok(PreStepAdmission::enter());
        }
        let skill_state = collect_session_skill_state(session);
        let mut payload = json!({
            "session_id": self.session_id,
            "turn": turn,
            "step": step,
            "messages": batch,
            "tool_names": tool_step.tool_names(),
            "preset_id": self.pre_step_ctx.preset_id,
            "allowed_skills": self.pre_step_ctx.allowed_skills,
            "excluded_skills": self.pre_step_ctx.excluded_skills,
            "injected_history": skill_state.injected_history,
            "active_skills": skill_state.active_skills,
            "active_skills_compacted": skill_state.active_skills_compacted,
            "reject": false,
            "starts_series": false,
        });
        if let Some(root) = &self.pre_step_ctx.workspace_root {
            payload["workspace_root"] = json!(root);
        }
        if let Some(digest) = &self.pre_step_ctx.workspace_snapshot {
            payload["workspace_snapshot"] = json!(digest);
        }
        let intercept = bus.run_intercept(
            EventEnvelope::new(
                TOPIC_AGENT_PRE_STEP,
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                &self.tool_principal,
                payload,
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        );
        let res = with_binding(
            &self.session_id,
            self.pre_step_ctx.workspace_binding.as_ref(),
            intercept,
        )
        .await
        .map_err(|e| CoreError::Harness(format!("pre_step intercept failed: {e}")))?;

        if res.get("reject").and_then(Value::as_bool).unwrap_or(false) {
            let reason = res
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            return Ok(PreStepAdmission::reject(reason));
        }
        let starts_series = res
            .get("starts_series")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let rewritten_batch = res
            .get("messages")
            .and_then(|v| serde_json::from_value::<Vec<QueuedInput>>(v.clone()).ok())
            .filter(|rewritten| rewritten.as_slice() != batch);
        Ok(PreStepAdmission::Enter {
            rewritten_batch,
            starts_series,
        })
    }

    async fn on_before_model(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        crate::runtime::turn_quota::ensure_current_turn_active(None).await?;
        self.host_slot
            .current()
            .update_session_snapshot(session.clone());
        let _ = SystemPromptAssembler::maybe_append_runtime_reminder(
            session,
            self.event_bus.as_ref(),
            &self.session_id,
            &self.tool_principal,
            turn,
            step,
        )
        .await?;
        Ok(())
    }

    async fn on_compaction_committed(
        &self,
        session: &SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        self.save_checkpoint_best_effort(session).await;
        Ok(())
    }

    async fn on_after_model(
        &self,
        session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        self.drain_next_step_inbox(session)
    }

    async fn on_after_tool_batch(
        &self,
        session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        // Post-tool cleanup also runs on the `aborted_mid_tools` cancellation path before
        // `StepEnd` / `TurnEnd(Aborted)`. Quota admission remains enforced at `run_locked_turn`,
        // `await_with_parent_yield`, `DynamicCompositeToolHost::call*`, and `on_before_model`.
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        for (parent_call_id, records) in self.host_slot.current().drain_ptc_records() {
            record_ptc_dispatches(session, &parent_call_id, &records, now_ms, "harness-v2")?;
        }
        for payload in self.host_slot.drain_event_bus_session_events() {
            session.append(payload, now_ms, None, vec![], "harness-v2", false)?;
        }
        for snapshot in self.coordination.drain_task_updates() {
            session.append(
                SessionEventPayload::TeamTaskUpdated { snapshot },
                now_ms,
                None,
                vec![],
                "harness-v2",
                false,
            )?;
        }
        for entry in self.coordination.drain_subagents() {
            session.append(
                SessionEventPayload::SubagentCatalogAdded { entry },
                now_ms,
                None,
                vec![],
                "harness-v2",
                false,
            )?;
        }
        self.drain_next_step_inbox(session)?;
        Ok(())
    }

    fn on_stream_frame(&self, frame: &AssistantStreamFrame) {
        let _ = self.tx.send(HarnessEvent::StreamFrame {
            session_id: self.session_id.clone(),
            tenant_id: self.tenant_id.clone(),
            frame: frame.clone(),
        });
    }

    async fn on_request_error(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
        _error: &CoreError,
    ) -> CoreResult<StepErrorRecovery> {
        Ok(StepErrorRecovery::Fail)
    }

    async fn on_session_progress(
        &self,
        session: &SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        self.journal.flush_pending(session).await?;
        let persisted = self.journal.persisted_len();
        self.pending_requeue.discard_ready(persisted);
        if let Some(store) = &self.durable_inbox {
            let ready_keys = self.pending_durable_acks.take_ready(persisted);
            for key in ready_keys {
                let _ = store.delete(&key).await;
            }
        }
        let ready_lanes = self.pending_lane_marks.take_ready(persisted);
        if !ready_lanes.is_empty() {
            let tenant = self.tenant_id.as_deref().unwrap_or("default");
            if self.inbox.mark_lanes_flushed(tenant, &ready_lanes) {
                self.inbox_state_tx.send_modify(|s| {
                    s.flushed_gen = s.flushed_gen.wrapping_add(1);
                });
            }
        }
        let events = session.events();
        let prev = self.broadcasted_len.swap(events.len(), Ordering::SeqCst);
        if prev < events.len() {
            for ev in &events[prev..] {
                let _ = self.tx.send(HarnessEvent::SessionEvent {
                    session_id: self.session_id.clone(),
                    tenant_id: self.tenant_id.clone(),
                    event: ev.clone(),
                });
            }
            let snap_res = {
                let mut reg =
                    super::plugin_projections::registry(&self.projections, self.event_bus.as_ref())
                        .await;
                reg.snapshot(session)
            };
            if let Ok(mut snap) = snap_res {
                merge_pending_approvals(&self.approvals, &self.session_id, &mut snap);
                let _ = self.tx.send(HarnessEvent::Projection {
                    session_id: self.session_id.clone(),
                    tenant_id: self.tenant_id.clone(),
                    snapshot: snap,
                });
            }
        }
        Ok(())
    }
}

pub(crate) fn merge_pending_approvals(
    approvals: &ApprovalLedger,
    session_id: &str,
    snap: &mut SessionProjectionsSnapshot,
) {
    for item in approvals.list_pending(session_id) {
        if !snap.pending_hitl_calls.contains(&item.call_id) {
            snap.pending_hitl_calls.push(item.call_id);
        }
    }
}
