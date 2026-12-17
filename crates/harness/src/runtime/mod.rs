//! Modular `HarnessRuntime` orchestration kernel:
//! - `actor_registry`: bounded LRU + idle-TTL `SessionActorRegistry`, `SessionInbox`, `ActiveTurnGuard`
//! - `approval_broker`: inline async `ApprovalBroker` + tenant-fenced `ApprovalLedger`
//! - `dispatch`: turn execution, inline approval resolution, and subagent facades
//! - `durable_inbox`: crash-safe write-ahead pending inbox port & ack tracker
//! - `prompt_assembler`: surface-derived `SystemPromptAssembler`
//! - `snapshot`: O(tail) checkpoint-accelerated `snapshot()`, loading, and zero-copy forking
//! - `steer_inbox`: live steering, Dekker inbox flush, idle wakeup, and startup recovery
//! - `step_hooks`: per-step `ToolStepProvider` and `BroadcastLoopHook`
//! - `subagent_coordinator`: managed `SubagentTree` coordinator + cascading cancellation
//! - `turn_executor`: single-turn loop driver setup, flush, and checkpoint persistence

pub mod actor_registry;
pub mod approval_broker;
pub mod dispatch;

/// Request identity and authority rechecked after acquiring a session actor.
pub struct InputFence<'a> {
    pub message_id: &'a str,
    pub session_created_at_ms: u64,
    pub authorized: &'a (dyn Fn() -> bool + Send + Sync),
}

pub mod durable_inbox;
pub mod lease_fence;
pub mod live_input;
mod plugin_projections;
pub mod prompt_assembler;
mod session_delete;
pub mod snapshot;
mod steer_inbox;
pub mod step_hooks;
pub mod subagent_coordinator;
mod subagent_queries;
mod subagent_storage;
pub mod turn_executor;
mod workspace_model;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::agent::doom_loop::SupervisorPort;
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::ptc::PtcRuntimePort;
use agistack_core::agent::session::{EpochHeader, SessionHeader, SessionPersistencePort};
use agistack_core::agent::session_lease::SessionLeasePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::subagent::SubagentProvider;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{CoreError, CoreResult, ProjectionCheckpointPort, ToolHost};
use agistack_runtime::{HostEventBus, Volatile};
use tokio::sync::broadcast;

use crate::attachments::AttachmentStorePort;
use crate::audit_log::{AuditLogService, AuditPersistencePort, AuditRecordInput};
use crate::event_bridge::EventBusToolPolicy;
use crate::fs_observation::{FsObservationPolicy, FsPortFactory, WorkspaceAuthValidator};
use crate::guards::{
    PermissionPreset, PermissionPresetPolicy, RepeatToolReminderPolicy, TimeoutAroundMiddleware,
};
use crate::preset::PresetCatalog;
use crate::runtime::actor_registry::{SessionActorRegistry, SessionSlot, SlotLockGuard};
use crate::runtime::approval_broker::{ApprovalBroker, ApprovalLedger, PendingApproval};
use crate::runtime::snapshot::HarnessApprovalNotifier;
use crate::runtime::subagent_coordinator::SubagentCoordinator;
use crate::session_ops::normalize_tenant_id;
use crate::session_workspace::WorkspaceMounts;
use crate::supervisor::LlmSupervisor;

pub use crate::runtime_types::{HarnessConfig, HarnessEvent};

/// Unified AGI Stack Agent Harness powering `--profile cloud|desktop|headless|acp`.
/// Single-mode EventBus architecture: zero direct feature-service coupling.
pub struct HarnessRuntime {
    pub(crate) config: HarnessConfig,
    pub(crate) workspace_mounts: RwLock<WorkspaceMounts>,
    pub(crate) persistence: Arc<dyn SessionPersistencePort>,
    pub(crate) session_leases: Option<Arc<dyn SessionLeasePort>>,
    pub(crate) lease_owner_id: String,
    pub(crate) projection_checkpoints: Option<Arc<dyn ProjectionCheckpointPort>>,
    pub(crate) durable_inbox: Option<Arc<dyn durable_inbox::DurableInboxPort>>,
    model: Arc<Volatile<Arc<dyn SurfaceModelPort>>>,
    provider_model: Arc<Volatile<(String, String)>>,
    base_compaction: CompactionPolicy,
    pub(crate) compaction_policy: Arc<Volatile<CompactionPolicy>>,
    model_context_window: Arc<Volatile<Option<u64>>>,
    pub(crate) use_llm_compaction: Arc<Volatile<bool>>,
    permission_preset: Arc<Volatile<PermissionPreset>>,
    tool_timeout_ms: Arc<Volatile<u64>>,
    pub(crate) approvals: ApprovalLedger,
    pub(crate) fs_observations: FsObservationPolicy,
    pub(crate) repeat_tool_policy: RepeatToolReminderPolicy,
    pub(crate) spill: Option<Arc<dyn SpillStorePort>>,
    pub(crate) ptc: Option<Arc<dyn PtcRuntimePort>>,
    pub(crate) supervisor: Arc<Volatile<Option<Arc<dyn SupervisorPort>>>>,
    pub(crate) tool_providers: Vec<Arc<dyn ToolHost>>,
    pub(crate) dynamic_tool_providers: Arc<RwLock<BTreeMap<String, Arc<dyn ToolHost>>>>,
    pub(crate) pipeline: Arc<ToolExecutionPipeline>,
    presets: Arc<PresetCatalog>,
    pub(crate) attachments: Option<Arc<dyn AttachmentStorePort>>,
    pub(crate) audit: AuditLogService,
    pub(crate) event_bus: Option<HostEventBus>,
    pub(crate) events_tx: broadcast::Sender<HarnessEvent>,
    pub(crate) actors: Arc<SessionActorRegistry>,
    pub(crate) subagents: Arc<SubagentCoordinator>,
    pub(crate) self_weak: RwLock<Weak<Self>>,
}

impl HarnessRuntime {
    pub fn new(
        config: HarnessConfig,
        persistence: Arc<dyn SessionPersistencePort>,
        model: Arc<dyn SurfaceModelPort>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(2048);
        let provider_model = Arc::new(Volatile::new((
            config.default_provider.clone(),
            config.default_model.clone(),
        )));
        let base_compaction = config.compaction.clone();
        let compaction_policy = Arc::new(Volatile::new(base_compaction.clone()));
        let model_context_window = Arc::new(Volatile::new(None));
        let use_llm_compaction = Arc::new(Volatile::new(config.use_llm_compaction_summarizer));
        let permission_preset = Arc::new(Volatile::new(config.default_permission_preset));
        let tool_timeout_ms = Arc::new(Volatile::new(config.default_tool_timeout_ms));
        let approvals = ApprovalLedger::new();
        // Freeze the initial mount at registration, matching workspace-tool grants
        // even on platforms where temp directories use a symlinked prefix.
        let initial_root = config
            .default_workspace_root
            .as_ref()
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()));
        let workspace_mounts = RwLock::new(WorkspaceMounts::startup(initial_root.as_deref()));
        let fs_observations = FsObservationPolicy::new(initial_root);
        let repeat_tool_policy = RepeatToolReminderPolicy::new(2);
        let actors = Arc::new(SessionActorRegistry::new(
            config.max_cached_slots,
            Duration::from_secs(config.slot_idle_ttl_secs),
        ));
        let subagents = Arc::new(SubagentCoordinator::new(
            config.max_active_subagents,
            config.max_subagent_depth,
        ));

        let mut base_pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        attach_guardrails(
            &mut base_pipeline,
            GuardrailDeps {
                preset: Arc::clone(&permission_preset),
                approvals: approvals.clone(),
                fs_observations: fs_observations.clone(),
                repeat_tool_policy: repeat_tool_policy.clone(),
                timeout_ms: Arc::clone(&tool_timeout_ms),
                event_bus: None,
                persistence: Arc::clone(&persistence),
                actors: Arc::clone(&actors),
                events_tx: events_tx.clone(),
            },
        );

        Self {
            config,
            workspace_mounts,
            persistence,
            session_leases: None,
            lease_owner_id: format!("host-{}", uuid::Uuid::new_v4().simple()),
            projection_checkpoints: None,
            durable_inbox: None,
            model: Arc::new(Volatile::new(model)),
            provider_model,
            base_compaction,
            compaction_policy,
            model_context_window,
            use_llm_compaction,
            permission_preset,
            tool_timeout_ms,
            approvals,
            fs_observations,
            repeat_tool_policy,
            spill: None,
            ptc: None,
            supervisor: Arc::new(Volatile::new(None)),
            tool_providers: Vec::new(),
            dynamic_tool_providers: Arc::new(RwLock::new(BTreeMap::new())),
            pipeline: Arc::new(base_pipeline),
            presets: Arc::new(PresetCatalog::builtin_default()),
            attachments: None,
            audit: AuditLogService::new(),
            event_bus: None,
            events_tx,
            actors,
            subagents,
            self_weak: RwLock::new(Weak::new()),
        }
    }

    pub fn with_fs_factory(self, factory: FsPortFactory) -> Self {
        self.fs_observations.set_fs_factory(factory);
        self
    }

    pub fn with_workspace_validator(self, validator: WorkspaceAuthValidator) -> Self {
        self.fs_observations.set_workspace_validator(validator);
        self
    }

    pub fn fs_observations(&self) -> &FsObservationPolicy {
        &self.fs_observations
    }

    pub(crate) fn broadcast_event(&self, event: HarnessEvent) {
        let _ = self.events_tx.send(event);
    }

    /// Attach the Host's [`HostEventBus`] for dynamic per-step tool discovery,
    /// `tools.pipeline` guards, `prompt.assemble` sections, and `agent.pre_step` admission.
    pub fn with_event_bus(mut self, bus: HostEventBus) -> Self {
        let mut next = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        attach_guardrails(
            &mut next,
            GuardrailDeps {
                preset: Arc::clone(&self.permission_preset),
                approvals: self.approvals.clone(),
                fs_observations: self.fs_observations.clone(),
                repeat_tool_policy: self.repeat_tool_policy.clone(),
                timeout_ms: Arc::clone(&self.tool_timeout_ms),
                event_bus: Some(bus.clone()),
                persistence: Arc::clone(&self.persistence),
                actors: Arc::clone(&self.actors),
                events_tx: self.events_tx.clone(),
            },
        );
        self.pipeline = Arc::new(next);
        self.event_bus = Some(bus);
        self
    }

    /// Attach a durable [`ProjectionCheckpointPort`] (e.g. `SqliteProjectionCheckpointStore`)
    /// so `snapshot()` folds strictly O(tail) events past the persisted checkpoint.
    pub fn with_projection_checkpoints(mut self, store: Arc<dyn ProjectionCheckpointPort>) -> Self {
        self.projection_checkpoints = Some(store);
        self
    }

    /// Attach a crash-safe write-ahead [`DurableInboxPort`](durable_inbox::DurableInboxPort)
    /// so accepted steers survive `SIGKILL` + restart even while a turn or idle wakeup holds
    /// `slot.lock`.
    pub fn with_durable_inbox(mut self, store: Arc<dyn durable_inbox::DurableInboxPort>) -> Self {
        self.durable_inbox = Some(store);
        self
    }

    /// Attach an optional distributed [`SessionLeasePort`] (e.g. Cloud PostgreSQL)
    /// to fence multi-instance turns and inbox flushes with epoch leases.
    pub fn with_session_leases(mut self, port: Arc<dyn SessionLeasePort>) -> Self {
        self.session_leases = Some(port);
        self
    }

    /// Override the host lease owner identity prefix used for distributed leases.
    pub fn with_lease_owner_id(mut self, owner_id: impl Into<String>) -> Self {
        let trimmed = owner_id.into();
        if !trimmed.trim().is_empty() {
            self.lease_owner_id = trimmed.trim().to_string();
        }
        self
    }

    pub fn into_arc(self) -> Arc<Self> {
        let arc = Arc::new(self);
        arc.bind_self();
        arc
    }

    pub fn bind_self(self: &Arc<Self>) {
        if let Ok(mut guard) = self.self_weak.write() {
            *guard = Arc::downgrade(self);
        }
    }

    pub fn with_spill(mut self, spill: Arc<dyn SpillStorePort>) -> Self {
        self.spill = Some(spill);
        self
    }

    pub fn with_ptc(mut self, ptc: Arc<dyn PtcRuntimePort>) -> Self {
        self.ptc = Some(ptc);
        self
    }

    pub fn with_supervisor(self, supervisor: Arc<dyn SupervisorPort>) -> Self {
        self.supervisor.set(Some(supervisor));
        self
    }

    pub fn with_tool_provider(mut self, host: Arc<dyn ToolHost>) -> Self {
        self.tool_providers.push(host);
        self
    }

    pub fn with_pipeline(mut self, pipeline: Arc<ToolExecutionPipeline>) -> Self {
        let mut next = (*pipeline).clone();
        attach_guardrails(
            &mut next,
            GuardrailDeps {
                preset: Arc::clone(&self.permission_preset),
                approvals: self.approvals.clone(),
                fs_observations: self.fs_observations.clone(),
                repeat_tool_policy: self.repeat_tool_policy.clone(),
                timeout_ms: Arc::clone(&self.tool_timeout_ms),
                event_bus: self.event_bus.clone(),
                persistence: Arc::clone(&self.persistence),
                actors: Arc::clone(&self.actors),
                events_tx: self.events_tx.clone(),
            },
        );
        self.pipeline = Arc::new(next);
        self
    }

    pub fn with_presets(mut self, presets: Arc<PresetCatalog>) -> Self {
        self.presets = presets;
        self
    }

    pub fn with_attachments(mut self, attachments: Arc<dyn AttachmentStorePort>) -> Self {
        self.attachments = Some(attachments);
        self
    }

    pub fn with_audit_persistence(self, store: Arc<dyn AuditPersistencePort>) -> CoreResult<Self> {
        self.audit.attach_persistence(store)?;
        Ok(self)
    }

    pub fn register_subagent_provider(&self, provider: Arc<dyn SubagentProvider>) {
        self.subagents.register_provider(provider);
    }

    pub fn register_dynamic_tool_provider(&self, name: impl Into<String>, host: Arc<dyn ToolHost>) {
        if let Ok(mut guard) = self.dynamic_tool_providers.write() {
            guard.insert(name.into(), host);
        }
    }

    pub fn remove_dynamic_tool_provider(&self, name: &str) -> bool {
        self.dynamic_tool_providers
            .write()
            .map(|mut guard| guard.remove(name).is_some())
            .unwrap_or(false)
    }

    pub fn list_dynamic_tool_providers(&self) -> Vec<String> {
        self.dynamic_tool_providers
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn all_tool_providers(&self) -> Vec<Arc<dyn ToolHost>> {
        let mut all = self.tool_providers.clone();
        if let Ok(guard) = self.dynamic_tool_providers.read() {
            for host in guard.values() {
                all.push(Arc::clone(host));
            }
        }
        all
    }

    pub fn list_tool_definitions(&self) -> Vec<agistack_core::tool_definition::ToolDefinition> {
        let mut seen = std::collections::BTreeSet::new();
        let mut defs = Vec::new();
        for provider in self.all_tool_providers() {
            if let Ok(list) = provider.tool_definitions() {
                for def in list {
                    if seen.insert(def.name.clone()) {
                        defs.push(def);
                    }
                }
            }
        }
        defs
    }

    pub fn config_summary(&self) -> serde_json::Value {
        let (provider, model) = self.current_provider_model();
        let policy = self.compaction_policy();
        serde_json::json!({
            "provider": provider,
            "model": model,
            "model_context_window": self.model_context_window(),
            "compaction_max_context_tokens": policy.max_context_tokens,
            "compaction_pressure_threshold_tokens": policy.pressure_threshold_tokens,
            "compaction_target_tokens": policy.target_tokens,
            "default_preset_id": self.config.default_preset_id,
            "permission_preset": self.permission_preset().as_str(),
            "tool_timeout_ms": self.tool_timeout_ms(),
            "max_steps_per_turn": self.config.max_steps_per_turn,
            "max_parallel_tool_calls": self.config.max_parallel_tool_calls,
            "max_active_subagents": self.config.max_active_subagents,
            "max_subagent_depth": self.config.max_subagent_depth,
            "ptc_enabled": self.ptc.is_some(),
            "dynamic_providers": self.list_dynamic_tool_providers(),
        })
    }

    pub(crate) fn active_model(&self) -> Arc<dyn SurfaceModelPort> {
        Arc::clone(self.model.get().as_ref())
    }

    pub fn audit(&self) -> &AuditLogService {
        &self.audit
    }

    pub fn rebind_model(
        &self,
        provider: impl Into<String>,
        model_name: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        enable_llm_intelligence: bool,
    ) {
        self.rebind_model_with_context_limit(
            provider,
            model_name,
            model,
            enable_llm_intelligence,
            None,
        );
    }

    pub fn rebind_model_with_context_limit(
        &self,
        provider: impl Into<String>,
        model_name: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        enable_llm_intelligence: bool,
        context_limit: Option<u64>,
    ) {
        let provider = provider.into();
        let model_name = model_name.into();
        self.model.set(Arc::clone(&model));
        self.provider_model
            .set((provider.clone(), model_name.clone()));
        self.use_llm_compaction.set(enable_llm_intelligence);
        let sanitized_limit = context_limit.filter(|&n| n > 0);
        self.model_context_window.set(sanitized_limit);
        let next_policy = match sanitized_limit {
            Some(limit) => self.base_compaction.with_context_limit(limit),
            None => self.base_compaction.clone(),
        };
        self.compaction_policy.set(next_policy);

        if enable_llm_intelligence {
            let header = EpochHeader {
                provider,
                model: model_name,
                reasoning_effort: None,
                max_tokens: Some(512),
                tool_names: vec!["submit_supervisor_verdict".into()],
            };
            let audit = self.audit.clone();
            let supervisor = LlmSupervisor::new("runtime-supervisor", model, header)
                .with_audit_hook(Arc::new(move |rec| {
                    audit.record(AuditRecordInput {
                        kind: "supervisor_verdict".into(),
                        session_id: None,
                        agent_id: rec.agent_id.clone(),
                        tool_name: "submit_supervisor_verdict".into(),
                        verdict: format!("{:?}:{:?}", rec.health, rec.next),
                        rationale: rec.rationale.clone(),
                        latency_ms: rec.latency_ms,
                        payload: serde_json::json!({
                            "trigger": rec.trigger_reason,
                            "round": rec.round,
                        }),
                    });
                }));
            self.supervisor.set(Some(Arc::new(supervisor)));
        } else {
            self.supervisor.set(None);
        }
    }

    pub fn current_provider_model(&self) -> (String, String) {
        self.provider_model.get().as_ref().clone()
    }

    pub fn compaction_policy(&self) -> CompactionPolicy {
        self.compaction_policy.get().as_ref().clone()
    }

    pub fn model_context_window(&self) -> Option<u64> {
        *self.model_context_window.get()
    }

    pub fn permission_preset(&self) -> PermissionPreset {
        *self.permission_preset.get()
    }

    pub fn set_permission_preset(&self, preset: PermissionPreset) {
        self.permission_preset.set(preset);
    }

    pub fn tool_timeout_ms(&self) -> u64 {
        *self.tool_timeout_ms.get()
    }

    pub fn set_tool_timeout_ms(&self, timeout_ms: u64) {
        self.tool_timeout_ms.set(timeout_ms.clamp(50, 300_000));
    }

    pub fn approvals(&self) -> &ApprovalLedger {
        &self.approvals
    }

    pub fn list_pending_approvals(&self, session_id: &str) -> Vec<PendingApproval> {
        self.approvals.list_pending(session_id)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HarnessEvent> {
        self.events_tx.subscribe()
    }

    pub fn presets(&self) -> &PresetCatalog {
        &self.presets
    }

    pub fn attachments(&self) -> Option<&Arc<dyn AttachmentStorePort>> {
        self.attachments.as_ref()
    }

    pub fn event_bus(&self) -> Option<&HostEventBus> {
        self.event_bus.as_ref()
    }

    pub async fn evict_idle_slots(&self) -> usize {
        self.actors.evict_idle_slots().await
    }

    pub async fn cached_slot_count(&self) -> usize {
        self.actors.cached_slot_count().await
    }

    pub async fn active_session_ids(&self) -> Vec<String> {
        self.actors.active_session_ids().await
    }

    pub(crate) async fn slot_for(&self, session_id: &str) -> Arc<SessionSlot> {
        self.actors.slot_for(session_id).await
    }

    pub(crate) async fn acquire_live_slot(
        &self,
        session_id: &str,
    ) -> (Arc<SessionSlot>, SlotLockGuard) {
        self.actors.acquire_live_slot(session_id).await
    }

    pub(crate) async fn acquire_live_slot_for_turn(
        &self,
        session_id: &str,
    ) -> CoreResult<(Arc<SessionSlot>, SlotLockGuard)> {
        self.actors.acquire_live_slot_for_turn(session_id).await
    }

    pub(crate) async fn evict_slot_if_current(&self, session_id: &str, slot: &Arc<SessionSlot>) {
        self.actors.evict_slot_if_current(session_id, slot).await;
    }

    pub(crate) async fn verify_session_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<SessionHeader> {
        let target = normalize_tenant_id(expected_tenant);
        let Some(header) = self.persistence.read_header(session_id).await? else {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' was deleted"
            )));
        };
        if normalize_tenant_id(&header.tenant_id) != target {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
        Ok(header)
    }

    pub(crate) async fn cancel_single_session_slot_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
    ) -> bool {
        let mut cancelled = false;
        if let Some(exp) = expected_tenant {
            let target = normalize_tenant_id(exp);
            if let Some(slot) = self.actors.get_existing(session_id).await {
                let (active_tenant, flag_opt) = slot.active_turn_cancel_snapshot();
                if active_tenant.as_deref() == Some(target.as_str()) {
                    if let Some(flag) = flag_opt {
                        flag.cancel();
                        cancelled = true;
                    }
                }
            }
            if self
                .approvals
                .cancel_session_waiters_for_tenant(session_id, &target)
                > 0
            {
                cancelled = true;
            }
        } else {
            if let Some(slot) = self.actors.get_existing(session_id).await {
                if let Some(flag) = slot.active_cancel_snapshot() {
                    flag.cancel();
                    cancelled = true;
                }
            }
            if self.approvals.cancel_session_waiters(session_id) > 0 {
                cancelled = true;
            }
        }
        cancelled
    }

    pub(crate) async fn cancel_single_session_slot(&self, session_id: &str) -> bool {
        self.cancel_single_session_slot_for_tenant(session_id, None)
            .await
    }

    /// Cooperatively cancel an active turn on `session_id`, wake suspended
    /// approval waiters, and cascade cancellation to all active subagent descendants.
    pub async fn cancel_session(&self, session_id: &str) -> bool {
        let mut cancelled = self.cancel_single_session_slot(session_id).await;
        if !self
            .subagents
            .cancel_descendants_of(self, session_id)
            .await
            .is_empty()
        {
            cancelled = true;
        }
        cancelled
    }

    pub async fn cancel_session_for_tenant(&self, session_id: &str, expected_tenant: &str) -> bool {
        let target = normalize_tenant_id(expected_tenant);
        if let Some(slot) = self.actors.get_existing(session_id).await {
            let (active_tenant, flag_opt) = slot.active_turn_cancel_snapshot();
            match active_tenant.as_deref() {
                Some(active) if active == target.as_str() => {
                    let mut cancelled = false;
                    if let Some(flag) = flag_opt {
                        flag.cancel();
                        cancelled = true;
                    }
                    if self
                        .approvals
                        .cancel_session_waiters_for_tenant(session_id, &target)
                        > 0
                    {
                        cancelled = true;
                    }
                    if !self
                        .subagents
                        .cancel_descendants_of_for_tenant(self, session_id, &target)
                        .await
                        .is_empty()
                    {
                        cancelled = true;
                    }
                    return cancelled;
                }
                Some(_) => return false,
                None => {}
            }
        }

        // Parent is idle or its slot was evicted: verify persistent tenant ownership
        // fail-closed before cancelling any waiters or running background subagent descendants.
        if self
            .verify_session_tenant(session_id, &target)
            .await
            .is_err()
        {
            return false;
        }
        let mut cancelled = self
            .approvals
            .cancel_session_waiters_for_tenant(session_id, &target)
            > 0;
        if !self
            .subagents
            .cancel_descendants_of_for_tenant(self, session_id, &target)
            .await
            .is_empty()
        {
            cancelled = true;
        }
        cancelled
    }
}

struct GuardrailDeps {
    preset: Arc<Volatile<PermissionPreset>>,
    approvals: ApprovalLedger,
    fs_observations: FsObservationPolicy,
    repeat_tool_policy: RepeatToolReminderPolicy,
    timeout_ms: Arc<Volatile<u64>>,
    event_bus: Option<HostEventBus>,
    persistence: Arc<dyn SessionPersistencePort>,
    actors: Arc<SessionActorRegistry>,
    events_tx: broadcast::Sender<HarnessEvent>,
}

fn attach_guardrails(pipeline: &mut ToolExecutionPipeline, deps: GuardrailDeps) {
    if let Some(bus) = deps.event_bus.clone() {
        pipeline.add_pre_policy(Arc::new(EventBusToolPolicy::with_persistence(
            bus,
            Arc::clone(&deps.persistence),
        )));
    }
    pipeline.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        deps.preset,
        deps.approvals.clone(),
    )));
    pipeline.add_pre_policy(Arc::new(deps.fs_observations.clone()));
    pipeline.add_around_middleware(Arc::new(TimeoutAroundMiddleware::new(deps.timeout_ms)));
    pipeline.add_around_middleware(Arc::new(deps.fs_observations));
    pipeline.add_post_policy(Arc::new(deps.repeat_tool_policy));

    let broker_actors = Arc::clone(&deps.actors);
    let notifier = Arc::new(HarnessApprovalNotifier {
        event_bus: deps.event_bus,
        actors: deps.actors,
        approvals: deps.approvals.clone(),
        events_tx: deps.events_tx,
        persistence: Arc::clone(&deps.persistence),
    });
    pipeline.set_approval_port(Arc::new(
        ApprovalBroker::new(deps.approvals, deps.persistence, Some(notifier))
            .with_actors(broker_actors),
    ));
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests_m2c.rs"]
mod tests_m2c;

#[cfg(test)]
#[path = "tests_m2c_iter2.rs"]
mod tests_m2c_iter2;

#[cfg(test)]
#[path = "tests_m2c_hitl.rs"]
mod tests_m2c_hitl;

#[cfg(test)]
#[path = "tests_m2c_remediation.rs"]
mod tests_m2c_remediation;

#[cfg(test)]
#[path = "tests_m2c_iter3_durability.rs"]
mod tests_m2c_iter3_durability;

#[cfg(test)]
#[path = "tests_m2c_iter4.rs"]
mod tests_m2c_iter4;

#[cfg(test)]
#[path = "tests_m2c_iter5_support.rs"]
mod tests_m2c_iter5_support;

#[cfg(test)]
#[path = "tests_m2c_iter5.rs"]
mod tests_m2c_iter5;

#[cfg(test)]
#[path = "tests_m2c_iter5_delete.rs"]
mod tests_m2c_iter5_delete;

#[cfg(test)]
#[path = "tests_m2c_iter6.rs"]
mod tests_m2c_iter6;

#[cfg(test)]
#[path = "tests_m2c_iter7.rs"]
mod tests_m2c_iter7;

#[cfg(test)]
#[path = "tests_m2c_iter8.rs"]
mod tests_m2c_iter8;
