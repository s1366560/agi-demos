//! Unified `HarnessRuntime` with per-session `SessionActor` serialization,
//! KV-cache-stable system prompt + change-only `<system-reminder>` projection,
//! two-stage compaction, and 3-frame canonical broadcast events.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use agistack_core::agent::compaction::{
    close_interrupted_compaction, open_compaction, CompactionRequest, CompactionSummarizerPort,
};
use agistack_core::agent::compaction_seam::{
    CompactionLoopHook, CompactionSeam, ExtractiveCompactionSummarizer, PrefixReusingLlmSummarizer,
    SyncedSessionJournal,
};
use agistack_core::agent::doom_loop::{CostBudget, SupervisorPort};
use agistack_core::agent::loop_driver::{
    AgentLoopDriver, LoopCancellation, LoopTurnResult, SurfaceModelPort,
};
use agistack_core::agent::projections::{enqueue_session_input, SessionProjectionsSnapshot};
use agistack_core::agent::ptc::PtcRuntimePort;
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionEventPayload,
    SessionHeader, SessionLog, SessionMetaUpdate, SessionPersistencePort, SurfaceOp,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_runtime::Volatile;
use async_trait::async_trait;
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

use crate::attachments::{AttachmentStorePort, LocalImageOffloadAuthority, SessionQueryTools};
use crate::composite_tools::CompositeToolHost;
use crate::deliverables::{DeliverablesService, DeliverablesTools};
use crate::guards::{
    ApprovalDecision, ApprovalLedger, PendingApproval, PermissionPreset, PermissionPresetPolicy,
    RepeatToolReminderPolicy, TimeoutAroundMiddleware,
};
use crate::orchestration::{GoalService, JobsService, OrchestrationTools, ScheduleService};
use crate::plan_todo::{PlanModePolicy, PlanService, PlanTodoTools, TodoService};
use crate::preset::{AgentPreset, PresetCatalog};
use crate::project_rules::ProjectRulesCatalog;
use crate::runtime_types::{BroadcastLoopHook, SessionSlot, SystemClock};
use crate::session_ops::{normalize_tenant_id, TenantScopedPersistence};
use crate::skills::{SkillCatalog, SkillTools};
use crate::state_ports::StatePersistencePort;
use crate::subagent_tools::{CoordinationTools, SubagentRunnerPort, SubagentSpawnOutcome};
use crate::supervisor::LlmSupervisor;
use crate::workflows::WorkflowService;

pub use crate::runtime_types::{HarnessConfig, HarnessEvent};

struct TurnInput<'a> {
    session_id: &'a str,
    expected_tenant: Option<&'a str>,
    prompt: &'a str,
    preset_id: Option<&'a str>,
    attachment_ids: &'a [String],
    depth: u32,
    source: MessageSource,
}

struct FlushBroadcast<'a> {
    session_id: &'a str,
    already_persisted: usize,
    already_broadcasted: usize,
    expected_tenant: Option<&'a str>,
    broadcast_tenant: Option<&'a str>,
}

struct WeakHarnessSubagentRunner {
    runtime: Weak<HarnessRuntime>,
    expected_tenant: Option<String>,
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
        let rt = self
            .runtime
            .upgrade()
            .ok_or_else(|| CoreError::Tool("harness runtime dropped".into()))?;
        if let Some(tenant) = self.expected_tenant.as_deref() {
            rt.spawn_subagent_turn_for_tenant(
                parent_session_id,
                tenant,
                prompt,
                preset_id,
                next_depth,
            )
            .await
        } else {
            rt.spawn_subagent_turn(parent_session_id, prompt, preset_id, next_depth)
                .await
        }
    }
}

/// RAII guard clearing `SessionSlot::active_tenant` even if a turn future is
/// dropped/aborted mid-execution. Lock order is strictly `slot.lock` ->
/// `slot.cancel` -> `slot.active_tenant` (sync leaf, never held across `.await`).
struct ActiveTenantGuard {
    active_tenant: Arc<std::sync::Mutex<Option<String>>>,
}

impl ActiveTenantGuard {
    async fn set(slot: &SessionSlot, cancel: LoopCancellation, tenant: Option<String>) -> Self {
        let mut cancel_guard = slot.cancel.lock().await;
        *cancel_guard = Some(cancel);
        if let Ok(mut active) = slot.active_tenant.lock() {
            *active = tenant;
        }
        Self {
            active_tenant: Arc::clone(&slot.active_tenant),
        }
    }
}

impl Drop for ActiveTenantGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active_tenant.lock() {
            *active = None;
        }
    }
}

/// Unified AGI Stack Agent Harness powering `--profile cloud|desktop|headless|acp`.
pub struct HarnessRuntime {
    pub(crate) config: HarnessConfig,
    pub(crate) default_workspace_root: RwLock<Option<std::path::PathBuf>>,
    pub(crate) persistence: Arc<dyn SessionPersistencePort>,
    model: Arc<Volatile<Arc<dyn SurfaceModelPort>>>,
    provider_model: Arc<Volatile<(String, String)>>,
    use_llm_compaction: Arc<Volatile<bool>>,
    permission_preset: Arc<Volatile<PermissionPreset>>,
    tool_timeout_ms: Arc<Volatile<u64>>,
    pub(crate) approvals: ApprovalLedger,
    pub(crate) fs_observations: crate::fs_observation::FsObservationPolicy,
    pub(crate) spill: Option<Arc<dyn SpillStorePort>>,
    pub(crate) ptc: Option<Arc<dyn PtcRuntimePort>>,
    supervisor: Arc<Volatile<Option<Arc<dyn SupervisorPort>>>>,
    pub(crate) tool_providers: Vec<Arc<dyn ToolHost>>,
    pub(crate) dynamic_tool_providers: Arc<RwLock<BTreeMap<String, Arc<dyn ToolHost>>>>,
    pub(crate) pipeline: Arc<ToolExecutionPipeline>,
    presets: Arc<PresetCatalog>,
    pub(crate) goals: GoalService,
    jobs: JobsService,
    schedules: ScheduleService,
    pub(crate) plans: PlanService,
    pub(crate) todos: TodoService,
    pub(crate) skills: SkillCatalog,
    pub(crate) deliverables: DeliverablesService,
    attachments: Option<Arc<dyn AttachmentStorePort>>,
    pub(crate) workflows: WorkflowService,
    pub(crate) project_rules: ProjectRulesCatalog,
    pub(crate) audit: crate::audit_log::AuditLogService,
    pub(crate) event_bus: Option<agistack_runtime::HostEventBus>,
    event_bus_only_tools: bool,
    events_tx: broadcast::Sender<HarnessEvent>,
    pub(crate) slots: Mutex<BTreeMap<String, Arc<SessionSlot>>>,
    self_weak: RwLock<Weak<Self>>,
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
        let use_llm_compaction = Arc::new(Volatile::new(config.use_llm_compaction_summarizer));
        let permission_preset = Arc::new(Volatile::new(config.default_permission_preset));
        let tool_timeout_ms = Arc::new(Volatile::new(config.default_tool_timeout_ms));
        let approvals = ApprovalLedger::new();
        let default_workspace_root = RwLock::new(config.default_workspace_root.clone());
        let fs_observations =
            crate::fs_observation::FsObservationPolicy::new(config.default_workspace_root.clone());
        let plans = PlanService::new();

        let mut base_pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        attach_guardrails(
            &mut base_pipeline,
            GuardrailDeps {
                preset: Arc::clone(&permission_preset),
                approvals: approvals.clone(),
                fs_observations: fs_observations.clone(),
                timeout_ms: Arc::clone(&tool_timeout_ms),
                plans: Some(plans.clone()),
                event_bus: None,
                persistence: Arc::clone(&persistence),
            },
        );

        Self {
            config,
            default_workspace_root,
            persistence,
            model: Arc::new(Volatile::new(model)),
            provider_model,
            use_llm_compaction,
            permission_preset,
            tool_timeout_ms,
            approvals,
            fs_observations,
            spill: None,
            ptc: None,
            supervisor: Arc::new(Volatile::new(None)),
            tool_providers: Vec::new(),
            dynamic_tool_providers: Arc::new(RwLock::new(BTreeMap::new())),
            pipeline: Arc::new(base_pipeline),
            presets: Arc::new(PresetCatalog::builtin_default()),
            goals: GoalService::new(),
            jobs: JobsService::new(),
            schedules: ScheduleService::new(),
            plans,
            todos: TodoService::new(),
            skills: SkillCatalog::new(),
            deliverables: DeliverablesService::new(),
            attachments: None,
            workflows: WorkflowService::new(),
            project_rules: ProjectRulesCatalog::new(),
            audit: crate::audit_log::AuditLogService::new(),
            event_bus: None,
            event_bus_only_tools: false,
            events_tx,
            slots: Mutex::new(BTreeMap::new()),
            self_weak: RwLock::new(Weak::new()),
        }
    }

    pub fn with_fs_factory(self, factory: crate::fs_observation::FsPortFactory) -> Self {
        self.fs_observations.set_fs_factory(factory);
        self
    }

    pub fn with_workspace_validator(
        self,
        validator: crate::fs_observation::WorkspaceAuthValidator,
    ) -> Self {
        self.fs_observations.set_workspace_validator(validator);
        self
    }

    pub fn fs_observations(&self) -> &crate::fs_observation::FsObservationPolicy {
        &self.fs_observations
    }

    pub(crate) fn broadcast_event(&self, event: HarnessEvent) {
        let _ = self.events_tx.send(event);
    }

    /// Attach the Host's [`agistack_runtime::HostEventBus`]. When `event_bus_only_tools`
    /// is true, ALL feature tools, policies, and prompt sections are discovered and
    /// invoked strictly via the Event Bus (zero hardcoded feature coupling).
    pub fn with_event_bus(
        mut self,
        bus: agistack_runtime::HostEventBus,
        event_bus_only_tools: bool,
    ) -> Self {
        let mut next = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        attach_guardrails(
            &mut next,
            GuardrailDeps {
                preset: Arc::clone(&self.permission_preset),
                approvals: self.approvals.clone(),
                fs_observations: self.fs_observations.clone(),
                timeout_ms: Arc::clone(&self.tool_timeout_ms),
                plans: (!event_bus_only_tools).then(|| self.plans.clone()),
                event_bus: Some(bus.clone()),
                persistence: Arc::clone(&self.persistence),
            },
        );
        self.pipeline = Arc::new(next);
        self.event_bus = Some(bus);
        self.event_bus_only_tools = event_bus_only_tools;
        self
    }

    /// Wrap this runtime in an `Arc` and register its weak back-reference so
    /// `spawn_subagent` can launch isolated child sessions without cyclic `Arc`s.
    pub fn into_arc(self) -> Arc<Self> {
        let arc = Arc::new(self);
        arc.bind_self();
        arc
    }

    /// Register an existing `Arc<HarnessRuntime>`'s weak handle for subagent spawning.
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
                timeout_ms: Arc::clone(&self.tool_timeout_ms),
                plans: (!self.event_bus_only_tools).then(|| self.plans.clone()),
                event_bus: self.event_bus.clone(),
                persistence: Arc::clone(&self.persistence),
            },
        );
        self.pipeline = Arc::new(next);
        self
    }

    pub fn with_presets(mut self, presets: Arc<PresetCatalog>) -> Self {
        self.presets = presets;
        self
    }

    pub fn with_schedules(mut self, schedules: ScheduleService) -> Self {
        self.schedules = schedules;
        self
    }

    pub fn with_skills(mut self, skills: SkillCatalog) -> Self {
        self.skills = skills;
        self
    }

    pub fn with_attachments(mut self, attachments: Arc<dyn AttachmentStorePort>) -> Self {
        self.attachments = Some(attachments);
        self
    }

    pub fn with_workflows(mut self, workflows: WorkflowService) -> Self {
        self.workflows = workflows;
        self
    }

    pub fn with_project_rules(mut self, project_rules: ProjectRulesCatalog) -> Self {
        self.project_rules = project_rules;
        self
    }

    /// Attach durable SQLite write-through persistence to PlanService, TodoService,
    /// DeliverablesService, GoalService, and WorkflowService, hydrating all prior
    /// state immediately so restarts lose zero workbench state.
    pub fn with_state_persistence(self, store: Arc<dyn StatePersistencePort>) -> CoreResult<Self> {
        self.plans.attach_persistence(Arc::clone(&store))?;
        self.todos.attach_persistence(Arc::clone(&store))?;
        self.deliverables.attach_persistence(Arc::clone(&store))?;
        self.goals.attach_persistence(Arc::clone(&store))?;
        self.workflows.attach_persistence(store)?;
        Ok(self)
    }

    pub fn with_audit_persistence(
        self,
        store: Arc<dyn crate::audit_log::AuditPersistencePort>,
    ) -> CoreResult<Self> {
        self.audit.attach_persistence(store)?;
        Ok(self)
    }

    /// Register or replace a named optional tool provider (`"lsp"`, `"browser"`,
    /// `"cua"`, etc.) live without restarting the host.
    pub fn register_dynamic_tool_provider(&self, name: impl Into<String>, host: Arc<dyn ToolHost>) {
        if let Ok(mut guard) = self.dynamic_tool_providers.write() {
            guard.insert(name.into(), host);
        }
    }

    /// Unmount a previously registered dynamic tool provider by name.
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

    /// List all currently registered tool definitions across static and dynamic plugin providers.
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

    /// Return a redacted snapshot of the active harness runtime configuration.
    pub fn config_summary(&self) -> serde_json::Value {
        let (provider, model) = self.current_provider_model();
        serde_json::json!({
            "provider": provider,
            "model": model,
            "default_preset_id": self.config.default_preset_id,
            "permission_preset": self.permission_preset().as_str(),
            "tool_timeout_ms": self.tool_timeout_ms(),
            "max_steps_per_turn": self.config.max_steps_per_turn,
            "max_parallel_tool_calls": self.config.max_parallel_tool_calls,
            "ptc_enabled": self.ptc.is_some(),
            "dynamic_providers": self.list_dynamic_tool_providers(),
            "skills_count": self.skills.list().len(),
            "workflows_count": self.workflows.list().len(),
            "rules_count": self.project_rules.list().len(),
        })
    }

    pub(crate) fn active_model(&self) -> Arc<dyn SurfaceModelPort> {
        Arc::clone(self.model.get().as_ref())
    }

    pub fn audit(&self) -> &crate::audit_log::AuditLogService {
        &self.audit
    }

    /// Live hot-swap of active model provider, compaction summarizer mode, and
    /// Agent-First `LlmSupervisor` without restarting the host process.
    pub fn rebind_model(
        &self,
        provider: impl Into<String>,
        model_name: impl Into<String>,
        model: Arc<dyn SurfaceModelPort>,
        enable_llm_intelligence: bool,
    ) {
        let provider = provider.into();
        let model_name = model_name.into();
        self.model.set(Arc::clone(&model));
        self.provider_model
            .set((provider.clone(), model_name.clone()));
        self.use_llm_compaction.set(enable_llm_intelligence);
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
                    audit.record(crate::audit_log::AuditRecordInput {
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

    pub fn goals(&self) -> &GoalService {
        &self.goals
    }

    pub fn jobs(&self) -> &JobsService {
        &self.jobs
    }

    pub fn schedules(&self) -> &ScheduleService {
        &self.schedules
    }

    pub fn plans(&self) -> &PlanService {
        &self.plans
    }

    pub fn todos(&self) -> &TodoService {
        &self.todos
    }

    pub fn skills(&self) -> &SkillCatalog {
        &self.skills
    }

    pub fn deliverables(&self) -> &DeliverablesService {
        &self.deliverables
    }

    pub fn attachments(&self) -> Option<&Arc<dyn AttachmentStorePort>> {
        self.attachments.as_ref()
    }

    pub fn workflows(&self) -> &WorkflowService {
        &self.workflows
    }

    pub fn project_rules(&self) -> &ProjectRulesCatalog {
        &self.project_rules
    }

    /// Spawn a background scheduler ticker that polls due schedules and dispatches
    /// scheduled turns into their owning sessions. Exits automatically when the
    /// `Arc<HarnessRuntime>` is dropped.
    pub fn start_scheduler_loop(
        self: &Arc<Self>,
        poll_interval: Duration,
    ) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(poll_interval);
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(rt) = weak.upgrade() else {
                    break;
                };
                let now_ms = chrono::Utc::now().timestamp_millis();
                for sched in rt.schedules.due_schedules(now_ms) {
                    if rt.schedules.mark_fired(&sched.id, now_ms).is_none() {
                        continue;
                    }
                    let rt_clone = Arc::clone(&rt);
                    let session_id = sched.scope_id.clone();
                    let prompt = format!("[Scheduled Trigger: {}]\n{}", sched.title, sched.prompt);
                    tokio::spawn(async move {
                        if let Err(err) = rt_clone.send_message(&session_id, &prompt, None).await {
                            tracing::warn!(
                                session_id = %session_id,
                                error = %err,
                                "scheduled turn dispatch failed"
                            );
                        }
                    });
                }
            }
        })
    }

    pub(crate) async fn slot_for(&self, session_id: &str) -> Arc<SessionSlot> {
        let mut guard = self.slots.lock().await;
        Arc::clone(
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(SessionSlot::new())),
        )
    }

    /// Acquire the lock for the currently live [`SessionSlot`] of `session_id`,
    /// retrying if a concurrent delete evicted the slot while waiting.
    pub(crate) async fn acquire_live_slot(
        &self,
        session_id: &str,
    ) -> (Arc<SessionSlot>, tokio::sync::OwnedMutexGuard<()>) {
        loop {
            let slot = self.slot_for(session_id).await;
            let guard = Arc::clone(&slot.lock).lock_owned().await;
            let still_current = self
                .slots
                .lock()
                .await
                .get(session_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &slot));
            if still_current {
                return (slot, guard);
            }
        }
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

    /// Cooperatively cancel an active turn on `session_id`.
    pub async fn cancel_session(&self, session_id: &str) -> bool {
        let slot = {
            let guard = self.slots.lock().await;
            guard.get(session_id).cloned()
        };
        let Some(slot) = slot else {
            return false;
        };
        let guard = slot.cancel.lock().await;
        if let Some(flag) = guard.as_ref() {
            flag.cancel();
            true
        } else {
            false
        }
    }

    /// Tenant-fenced cooperative cancellation: only cancels an active turn on
    /// `session_id` if the slot's currently executing turn belongs to `expected_tenant`.
    pub async fn cancel_session_for_tenant(&self, session_id: &str, expected_tenant: &str) -> bool {
        let target = normalize_tenant_id(expected_tenant);
        let slot = {
            let guard = self.slots.lock().await;
            guard.get(session_id).cloned()
        };
        let Some(slot) = slot else {
            return false;
        };
        let cancel_guard = slot.cancel.lock().await;
        let matches_tenant = slot
            .active_tenant
            .lock()
            .ok()
            .is_some_and(|active| active.as_deref() == Some(target.as_str()));
        if !matches_tenant {
            return false;
        }
        if let Some(flag) = cancel_guard.as_ref() {
            flag.cancel();
            true
        } else {
            false
        }
    }

    pub async fn list_sessions(&self) -> CoreResult<Vec<String>> {
        self.persistence.list_session_ids().await
    }

    pub async fn load_session(&self, session_id: &str) -> CoreResult<SessionLog> {
        let events = self.persistence.load_events(session_id).await?;
        let inherited = self
            .persistence
            .read_header(session_id)
            .await?
            .map_or(0, |h| h.inherited_event_count);
        SessionLog::from_events(session_id, events, inherited)
    }

    pub async fn snapshot(&self, session_id: &str) -> CoreResult<SessionProjectionsSnapshot> {
        let log = self.load_session(session_id).await?;
        let slot = self.slot_for(session_id).await;
        let mut reg = slot.projections.lock().await;
        reg.snapshot(&log)
    }

    /// Fork an existing session at its last closed turn boundary using O(1)
    /// zero-copy segment sharing whenever the persistence backend supports it.
    pub async fn fork_session(&self, parent_id: &str, child_id: &str) -> CoreResult<SessionLog> {
        self.fork_session_at_inner(parent_id, child_id, None, None)
            .await
    }

    /// Tenant-fenced fork serializing against concurrent parent deletes on both
    /// zero-copy and non-zero-copy persistence backends.
    ///
    /// Must NOT be called reentrantly from inside an active turn on `parent_id`
    /// (in-turn subagent spawns invoke `fork_session_at_inner` directly instead).
    pub async fn fork_session_for_tenant(
        &self,
        parent_id: &str,
        child_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<SessionLog> {
        if parent_id == child_id || self.persistence.read_header(child_id).await?.is_some() {
            return Err(CoreError::Storage(format!(
                "session_id '{child_id}' already exists"
            )));
        }
        let ((parent_slot, _parent_guard), (child_slot, _child_guard)) = if parent_id < child_id {
            let p = self.acquire_live_slot(parent_id).await;
            let c = self.acquire_live_slot(child_id).await;
            (p, c)
        } else {
            let c = self.acquire_live_slot(child_id).await;
            let p = self.acquire_live_slot(parent_id).await;
            (p, c)
        };
        let res = self
            .fork_session_at_inner(parent_id, child_id, None, Some(expected_tenant))
            .await;
        if res.is_err() {
            if self
                .persistence
                .read_header(child_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(child_id, &child_slot).await;
            }
            if self
                .persistence
                .read_header(parent_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                self.evict_slot_if_current(parent_id, &parent_slot).await;
            }
        }
        res
    }

    async fn fork_session_at_inner(
        &self,
        parent_id: &str,
        child_id: &str,
        boundary_seq: Option<u64>,
        expected_tenant: Option<&str>,
    ) -> CoreResult<SessionLog> {
        let verified_parent = if let Some(exp) = expected_tenant {
            Some(self.verify_session_tenant(parent_id, exp).await?)
        } else {
            self.persistence.read_header(parent_id).await.ok().flatten()
        };
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut parent = self.load_session(parent_id).await?;
        if parent.events().is_empty() {
            if let Some(exp) = expected_tenant {
                let _ = self.verify_session_tenant(parent_id, exp).await?;
            }
        }
        let child = parent.fork(child_id, boundary_seq, now_ms)?;
        let inherited = child.inherited_event_count();
        let child_tenant = expected_tenant.map(normalize_tenant_id).or_else(|| {
            verified_parent
                .as_ref()
                .map(|h| normalize_tenant_id(&h.tenant_id))
        });

        let zero_copy_created = if let Some(exp) = expected_tenant {
            self.persistence
                .fork_session_zero_copy_for_tenant(parent_id, exp, child_id, inherited, now_ms)
                .await?
        } else {
            self.persistence
                .fork_session_zero_copy(parent_id, child_id, inherited, now_ms)
                .await?
        };

        if zero_copy_created {
            // Append only the newly seeded tail event(s) past the shared prefix.
            let tail = &child.events()[inherited as usize..];
            if !tail.is_empty() {
                if let Some(tenant) = child_tenant.as_deref() {
                    self.persistence
                        .append_events_for_tenant(child_id, tenant, tail)
                        .await?;
                } else {
                    self.persistence.append_events(child_id, tail).await?;
                }
            }
        } else {
            let parent_header = if let Some(exp) = expected_tenant {
                Some(self.verify_session_tenant(parent_id, exp).await?)
            } else {
                verified_parent
            };
            let parent_tenant = child_tenant
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let parent_workspace = parent_header.and_then(|h| h.workspace_root);
            let child_header = SessionHeader {
                session_id: child_id.to_string(),
                tenant_id: parent_tenant.clone(),
                format_version: 3,
                parent_session_id: Some(parent_id.to_string()),
                inherited_event_count: inherited,
                agent_preset: None,
                title: None,
                workspace_root: parent_workspace,
                pinned: false,
                archived: false,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            if expected_tenant.is_some() {
                if !self
                    .persistence
                    .create_header_if_absent(&child_header)
                    .await?
                {
                    return Err(CoreError::Storage(format!(
                        "session_id '{child_id}' already exists"
                    )));
                }
                self.persistence
                    .append_events_for_tenant(child_id, &parent_tenant, child.events())
                    .await?;
            } else {
                self.persistence.write_header(&child_header).await?;
                self.persistence
                    .append_events(child_id, child.events())
                    .await?;
            }
        }
        Ok(child)
    }

    /// Resolve a pending HITL approval or `ask_user` prompt and resume execution.
    pub async fn resolve_approval(
        &self,
        session_id: &str,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> CoreResult<LoopTurnResult> {
        self.resolve_approval_inner(session_id, None, call_id, decision)
            .await
    }

    /// Tenant-fenced variant of [`Self::resolve_approval`].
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
        let (slot, _turn_guard) = self.acquire_live_slot(session_id).await;
        if let Some(exp) = expected_tenant {
            let _ = self.verify_session_tenant(session_id, exp).await?;
        }
        let pending = self
            .approvals
            .take_pending(session_id, call_id)
            .ok_or_else(|| {
                CoreError::Tool(format!(
                    "no pending approval '{call_id}' for session '{session_id}'"
                ))
            })?;

        let (decision_tag, continuation) = match decision {
            ApprovalDecision::ApproveOnce => {
                self.approvals.grant_once_fingerprint(
                    session_id,
                    &pending.tool_name,
                    &pending.raw_arguments,
                );
                (
                    "approve_once",
                    format!(
                        "[HITL Approved Once] User approved tool '{}' (call_id={}) with arguments {}. Proceed to execute it now.",
                        pending.tool_name, pending.call_id, pending.raw_arguments
                    ),
                )
            }
            ApprovalDecision::ApproveSession => {
                self.approvals
                    .grant_session_tool(session_id, &pending.tool_name);
                (
                    "approve_session",
                    format!(
                        "[HITL Approved Session] User approved tool '{}' (call_id={}) for the rest of this session. Proceed now.",
                        pending.tool_name, pending.call_id
                    ),
                )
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
        self.run_turn_on_locked_slot(
            TurnInput {
                session_id,
                expected_tenant,
                prompt: &continuation,
                preset_id: None,
                attachment_ids: &[],
                depth: 0,
                source,
            },
            &slot,
        )
        .await
    }

    /// Enqueue a mid-turn `NextStep` steer message into a session without
    /// deadlocking against an active turn holding `slot.lock`.
    pub async fn steer_message(&self, session_id: &str, text: &str) -> CoreResult<()> {
        self.steer_message_inner(session_id, None, text).await
    }

    /// Tenant-fenced variant of [`Self::steer_message`] that refuses to resurrect
    /// a deleted session or inject steers into another tenant's reclaimed session.
    pub async fn steer_message_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        text: &str,
    ) -> CoreResult<()> {
        self.steer_message_inner(session_id, Some(expected_tenant), text)
            .await
    }

    async fn steer_message_inner(
        &self,
        session_id: &str,
        expected_tenant: Option<&str>,
        text: &str,
    ) -> CoreResult<()> {
        if let Some(exp) = expected_tenant {
            let _ = self.verify_session_tenant(session_id, exp).await?;
        }
        let slot = self.slot_for(session_id).await;
        let queued = QueuedInput {
            message_id: format!("steer-{}", Uuid::new_v4()),
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            source: MessageSource::User,
        };
        let res = match slot.lock.try_lock() {
            Ok(_guard) => {
                let event_tenant = if let Some(exp) = expected_tenant {
                    let _ = self.verify_session_tenant(session_id, exp).await?;
                    Some(normalize_tenant_id(exp))
                } else {
                    self.persistence
                        .read_header(session_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|h| normalize_tenant_id(&h.tenant_id))
                };
                let mut session = self.load_session(session_id).await?;
                let prev_len = session.events().len();
                let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                enqueue_session_input(&mut session, InboxTarget::NextStep, queued, now_ms)?;
                self.flush_and_broadcast(
                    &slot,
                    &session,
                    FlushBroadcast {
                        session_id,
                        already_persisted: prev_len,
                        already_broadcasted: prev_len,
                        expected_tenant,
                        broadcast_tenant: event_tenant.as_deref(),
                    },
                )
                .await
            }
            Err(_) => {
                // Active turn owns `slot.lock`; re-verify tenant ownership AFTER
                // acquiring the slot reference so a stale steer can never land in
                // another tenant's reclaimed session slot.
                if let Some(exp) = expected_tenant {
                    let _ = self.verify_session_tenant(session_id, exp).await?;
                }
                slot.pending_steers.lock().await.push(queued);
                Ok(())
            }
        };
        res
    }

    /// Send a user prompt to `session_id` and execute one complete agent turn.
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
            preset_id,
            attachment_ids: &[],
            depth: 0,
            source: MessageSource::User,
        })
        .await
    }

    /// Send a user prompt with optional local attachment IDs (images become
    /// `ContentBlock::ImageRef`, text/code files become bounded inline context).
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
            preset_id,
            attachment_ids,
            depth: 0,
            source: MessageSource::User,
        })
        .await
    }

    /// Tenant-fenced variant of [`Self::send_message_with_attachments`] that verifies
    /// `session_id` still belongs to `expected_tenant` after acquiring the per-session
    /// turn lock and fences every header/event persistence write during the turn.
    pub async fn send_message_with_attachments_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        prompt: &str,
        preset_id: Option<&str>,
        attachment_ids: &[String],
    ) -> CoreResult<LoopTurnResult> {
        self.send_message_at_depth(TurnInput {
            session_id,
            expected_tenant: Some(expected_tenant),
            prompt,
            preset_id,
            attachment_ids,
            depth: 0,
            source: MessageSource::User,
        })
        .await
    }

    async fn send_message_at_depth(&self, req: TurnInput<'_>) -> CoreResult<LoopTurnResult> {
        let (slot, _turn_guard) = self.acquire_live_slot(req.session_id).await;
        self.run_turn_on_locked_slot(req, &slot).await
    }

    async fn run_turn_on_locked_slot(
        &self,
        req: TurnInput<'_>,
        slot: &SessionSlot,
    ) -> CoreResult<LoopTurnResult> {
        let resolved_tenant = if let Some(expected) = req.expected_tenant {
            let _ = self.verify_session_tenant(req.session_id, expected).await?;
            Some(normalize_tenant_id(expected))
        } else {
            self.persistence
                .read_header(req.session_id)
                .await
                .ok()
                .flatten()
                .map(|h| normalize_tenant_id(&h.tenant_id))
        };
        let is_hitl_resolution = matches!(
            &req.source,
            MessageSource::Injected { producer } if producer.starts_with("hitl_resolution|")
        );
        if !is_hitl_resolution {
            self.approvals.clear_pending(req.session_id);
        }

        let cancel = LoopCancellation::new();
        let _active_guard = ActiveTenantGuard::set(slot, cancel.clone(), resolved_tenant).await;

        let result = self.run_locked_turn(req, slot, &cancel).await;

        {
            let mut cancel_guard = slot.cancel.lock().await;
            *cancel_guard = None;
            if let Ok(mut active) = slot.active_tenant.lock() {
                *active = None;
            }
        }
        result
    }

    pub async fn spawn_subagent_turn(
        &self,
        parent_session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.spawn_subagent_turn_inner(parent_session_id, None, prompt, preset_id, next_depth)
            .await
    }

    /// Tenant-fenced subagent spawn verifying `parent_session_id` belongs to
    /// `expected_tenant` before loading, forking, or creating the child session.
    /// Does not acquire `parent_session_id`'s slot lock so reentrant in-turn
    /// `spawn_subagent` tool calls cannot self-deadlock.
    pub async fn spawn_subagent_turn_for_tenant(
        &self,
        parent_session_id: &str,
        expected_tenant: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.spawn_subagent_turn_inner(
            parent_session_id,
            Some(expected_tenant),
            prompt,
            preset_id,
            next_depth,
        )
        .await
    }

    async fn spawn_subagent_turn_inner(
        &self,
        parent_session_id: &str,
        expected_tenant: Option<&str>,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome> {
        let child_session_id = format!("sub-{}", &Uuid::new_v4().to_string()[..12]);
        let resolved_preset = preset_id
            .and_then(|id| self.presets.get(id))
            .or_else(|| self.presets.get(&self.config.default_preset_id))
            .map(|p| p.id.clone())
            .unwrap_or_else(|| self.config.default_preset_id.clone());

        let (parent_header, child_expected_tenant) = if let Some(exp) = expected_tenant {
            let hdr = self.verify_session_tenant(parent_session_id, exp).await?;
            (Some(hdr), Some(normalize_tenant_id(exp)))
        } else {
            let hdr = self
                .persistence
                .read_header(parent_session_id)
                .await
                .ok()
                .flatten();
            let tenant = hdr.as_ref().map(|h| normalize_tenant_id(&h.tenant_id));
            (hdr, tenant)
        };

        let parent = self.load_session(parent_session_id).await?;
        let last_closed = parent
            .events()
            .iter()
            .rposition(|ev| matches!(ev.payload, SessionEventPayload::TurnEnd { .. }))
            .map(|idx| idx as u64);

        if let Some(boundary) = last_closed {
            self.fork_session_at_inner(
                parent_session_id,
                &child_session_id,
                Some(boundary),
                child_expected_tenant.as_deref(),
            )
            .await?;
        } else if let Some(exp) = expected_tenant {
            let fresh_parent = self.verify_session_tenant(parent_session_id, exp).await?;
            let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            let child_header = SessionHeader {
                session_id: child_session_id.clone(),
                tenant_id: normalize_tenant_id(exp),
                format_version: 3,
                parent_session_id: Some(parent_session_id.to_string()),
                inherited_event_count: 0,
                agent_preset: Some(resolved_preset.clone()),
                title: Some(prompt.chars().take(80).collect()),
                workspace_root: fresh_parent.workspace_root,
                pinned: false,
                archived: false,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            if !self
                .persistence
                .create_header_if_absent(&child_header)
                .await?
            {
                return Err(CoreError::Storage(format!(
                    "session_id '{child_session_id}' already exists"
                )));
            }
        } else {
            let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            let parent_tenant = child_expected_tenant
                .clone()
                .unwrap_or_else(|| "default".to_string());
            let parent_workspace = parent_header.and_then(|h| h.workspace_root);
            let _ = self
                .persistence
                .write_header(&SessionHeader {
                    session_id: child_session_id.clone(),
                    tenant_id: parent_tenant,
                    format_version: 3,
                    parent_session_id: Some(parent_session_id.to_string()),
                    inherited_event_count: 0,
                    agent_preset: Some(resolved_preset.clone()),
                    title: Some(prompt.chars().take(80).collect()),
                    workspace_root: parent_workspace,
                    pinned: false,
                    archived: false,
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                })
                .await;
        }

        let res = self
            .send_message_at_depth(TurnInput {
                session_id: &child_session_id,
                expected_tenant: child_expected_tenant.as_deref(),
                prompt,
                preset_id: Some(&resolved_preset),
                attachment_ids: &[],
                depth: next_depth,
                source: MessageSource::User,
            })
            .await?;

        let reason = match res.reason {
            agistack_core::agent::session::TurnEndReason::Completed => "completed",
            agistack_core::agent::session::TurnEndReason::Aborted => "aborted",
            agistack_core::agent::session::TurnEndReason::Error => "error",
            agistack_core::agent::session::TurnEndReason::MaxSteps => "max_steps",
            agistack_core::agent::session::TurnEndReason::Refusal => "refusal",
            agistack_core::agent::session::TurnEndReason::AwaitingHuman => "awaiting_human",
        }
        .to_string();

        Ok(SubagentSpawnOutcome {
            child_session_id,
            preset_id: resolved_preset,
            turn: res.turn,
            steps_executed: res.steps_executed,
            reason,
            final_text: res.final_text,
        })
    }

    async fn run_locked_turn(
        &self,
        req: TurnInput<'_>,
        slot: &SessionSlot,
        cancel: &LoopCancellation,
    ) -> CoreResult<LoopTurnResult> {
        let TurnInput {
            session_id,
            expected_tenant,
            prompt,
            preset_id,
            attachment_ids,
            depth,
            source,
        } = req;
        let (verified_tenant, broadcast_tenant, header_workspace_root) =
            if let Some(expected) = expected_tenant {
                let hdr = self.verify_session_tenant(session_id, expected).await?;
                let norm = normalize_tenant_id(expected);
                (Some(norm.clone()), Some(norm), hdr.workspace_root)
            } else {
                let hdr = self
                    .persistence
                    .read_header(session_id)
                    .await
                    .ok()
                    .flatten();
                let tenant = hdr.as_ref().map(|h| normalize_tenant_id(&h.tenant_id));
                let ws = hdr.and_then(|h| h.workspace_root);
                (None, tenant, ws)
            };
        let session_tenant_id = broadcast_tenant
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let tool_principal =
            crate::event_bridge::session_tool_principal(&session_tenant_id, session_id);
        let turn_persistence: Arc<dyn SessionPersistencePort> = match verified_tenant.as_deref() {
            Some(tenant) => Arc::new(TenantScopedPersistence::new(
                Arc::clone(&self.persistence),
                tenant,
            )),
            None => Arc::clone(&self.persistence),
        };
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let preset = preset_id
            .and_then(|id| self.presets.get(id))
            .or_else(|| self.presets.get(&self.config.default_preset_id))
            .cloned()
            .unwrap_or_else(AgentPreset::fallback_default);

        let mut session = self.load_session(session_id).await?;
        let effective_workspace_root: Option<String> = session
            .fold_workspace_root(header_workspace_root.as_deref())
            .map(str::to_string)
            .or_else(|| {
                self.default_workspace_root()
                    .map(|p| p.to_string_lossy().into_owned())
            });
        self.fs_observations
            .set_session_superadmin(session_id, tool_principal.is_platform_superadmin());
        if let Some(ref ws) = effective_workspace_root {
            self.fs_observations
                .set_session_workspace(session_id, std::path::PathBuf::from(ws));
        }

        // Close any stale interrupted compaction left behind by a prior crash
        // now that this actor owns `slot.lock` exclusively.
        if let Some(open_id) = open_compaction(&session).map(str::to_owned) {
            let open_meta = session.iter_events().rev().find_map(|ev| {
                if let SessionEventPayload::CompactionStart {
                    compaction_id,
                    turn,
                } = &ev.payload
                {
                    if compaction_id == &open_id {
                        return Some((*turn, ev.generation_digest.clone()));
                    }
                }
                None
            });
            if let Some((start_turn, gen_digest)) = open_meta {
                let (provider, model) = self.current_provider_model();
                let req = CompactionRequest {
                    id: &open_id,
                    start_seq: 0,
                    end_seq: 0,
                    turn: start_turn,
                    timestamp_ms: now_ms,
                    provider: &provider,
                    model: &model,
                    generation_digest: &gen_digest,
                };
                if let Err(err) =
                    close_interrupted_compaction(&mut session, turn_persistence.as_ref(), req).await
                {
                    tracing::warn!(
                        session_id = %session_id,
                        compaction_id = %open_id,
                        error = %err,
                        "failed to close interrupted compaction marker"
                    );
                }
            }
        }

        let mut persisted_len = session.events().len();

        // Write static SystemMessage ONCE before first surface node for KV-cache prefix stability.
        if session.surface().nodes().is_empty() {
            let mut static_prompt = preset.system_prompt.clone();
            if self.event_bus_only_tools {
                if let Some(bus) = &self.event_bus {
                    for sec in crate::event_bridge::collect_event_bus_prompt_sections(
                        bus,
                        session_id,
                        &tool_principal,
                        "static",
                        0,
                        0,
                    )
                    .await
                    {
                        static_prompt.push_str("\n\n");
                        static_prompt.push_str(&sec);
                    }
                }
            } else if let Some(rules_block) = self.project_rules.render_static_section() {
                static_prompt.push_str(&rules_block);
            }
            let auto_title = if matches!(source, MessageSource::User) && !prompt.trim().is_empty() {
                Some(prompt.trim().chars().take(80).collect())
            } else {
                None
            };
            if let Some(expected) = verified_tenant.as_deref() {
                let hdr = self.verify_session_tenant(session_id, expected).await?;
                let title_to_set = if hdr
                    .title
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|t| !t.is_empty())
                {
                    None
                } else {
                    auto_title
                };
                let updated = self
                    .persistence
                    .update_session_meta_for_tenant(
                        session_id,
                        expected,
                        &SessionMetaUpdate {
                            title: title_to_set,
                            workspace_root: None,
                            pinned: None,
                            archived: None,
                        },
                        now_ms,
                    )
                    .await?;
                if !updated {
                    let _ = self.verify_session_tenant(session_id, expected).await?;
                    return Err(CoreError::Storage(format!(
                        "session '{session_id}' was deleted"
                    )));
                }
            } else {
                let existing = self
                    .persistence
                    .read_header(session_id)
                    .await
                    .ok()
                    .flatten();
                let title = existing
                    .as_ref()
                    .and_then(|h| h.title.clone())
                    .filter(|t| !t.trim().is_empty())
                    .or(auto_title);
                let existing_tenant = existing
                    .as_ref()
                    .map(|h| h.tenant_id.trim())
                    .filter(|t| !t.is_empty())
                    .unwrap_or("default")
                    .to_string();
                let _ = self
                    .persistence
                    .write_header(&SessionHeader {
                        session_id: session_id.to_string(),
                        tenant_id: existing_tenant,
                        format_version: 3,
                        parent_session_id: existing
                            .as_ref()
                            .and_then(|h| h.parent_session_id.clone()),
                        inherited_event_count: existing
                            .as_ref()
                            .map_or(0, |h| h.inherited_event_count),
                        agent_preset: Some(preset.id.clone()),
                        title,
                        workspace_root: existing.as_ref().and_then(|h| h.workspace_root.clone()),
                        pinned: existing.as_ref().is_some_and(|h| h.pinned),
                        archived: existing.as_ref().is_some_and(|h| h.archived),
                        created_at_ms: existing.as_ref().map_or(now_ms, |h| h.created_at_ms),
                        updated_at_ms: now_ms,
                    })
                    .await;
            }
            if !static_prompt.trim().is_empty() {
                session.append(
                    SessionEventPayload::SystemMessage {
                        turn: 0,
                        step: 0,
                        content: vec![ContentBlock::Text {
                            text: static_prompt,
                        }],
                        source_id: preset.id.clone(),
                        reset: false,
                    },
                    now_ms,
                    Some(SurfaceOp::Append),
                    vec![],
                    "harness-v2",
                    false,
                )?;
            }
            if let Some(ws) = header_workspace_root
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if session.fold_workspace_root(None).is_none() {
                    session.append(
                        SessionEventPayload::WorkspaceRootChanged {
                            workspace_root: ws.to_string(),
                        },
                        now_ms,
                        None,
                        vec![],
                        "harness-v2",
                        false,
                    )?;
                }
            }
        }

        let mut user_blocks = Vec::new();
        if !prompt.is_empty() || attachment_ids.is_empty() {
            user_blocks.push(ContentBlock::Text {
                text: prompt.to_string(),
            });
        }
        if let Some(store) = &self.attachments {
            for att_id in attachment_ids {
                if let Some((meta, bytes)) = store.read_bytes(att_id)? {
                    if meta.session_id != session_id {
                        continue;
                    }
                    if meta.mime_type.starts_with("image/") {
                        user_blocks.push(ContentBlock::ImageRef {
                            media_id: meta.id,
                            mime_type: meta.mime_type,
                            offloaded: false,
                        });
                    } else if let Ok(text) = std::str::from_utf8(&bytes) {
                        let preview: String = text.chars().take(16_384).collect();
                        user_blocks.push(ContentBlock::Text {
                            text: format!(
                                "[Attachment {} ({}, {} bytes)]\n{}",
                                meta.filename, meta.mime_type, meta.byte_size, preview
                            ),
                        });
                    } else {
                        user_blocks.push(ContentBlock::Text {
                            text: format!(
                                "[Binary Attachment {} ({}, {} bytes, id={})]",
                                meta.filename, meta.mime_type, meta.byte_size, meta.id
                            ),
                        });
                    }
                }
            }
        }

        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("msg-{}", Uuid::new_v4()),
                content: user_blocks,
                source,
            },
            now_ms,
        )?;

        let turn = session
            .iter_events()
            .filter_map(|e| match e.payload {
                SessionEventPayload::TurnStart { turn } => Some(turn),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;

        let spawner: Option<Arc<dyn SubagentRunnerPort>> = self
            .self_weak
            .read()
            .ok()
            .filter(|w| w.strong_count() > 0)
            .map(|w| {
                Arc::new(WeakHarnessSubagentRunner {
                    runtime: w.clone(),
                    expected_tenant: verified_tenant.clone(),
                }) as Arc<dyn SubagentRunnerPort>
            });

        let coordination = Arc::new(CoordinationTools::new(
            session_id,
            &session,
            preset.can_spawn,
            depth,
            preset.max_spawn_depth,
            spawner,
        ));

        let mut composite =
            CompositeToolHost::new(session_id, session.clone(), Arc::clone(&self.pipeline))
                .with_allowed_patterns(preset.allowed_tools.clone());

        let mut dynamic_safe_names: Vec<String> = self.config.concurrency_safe_tools.clone();

        if self.event_bus_only_tools {
            if let Some(bus) = &self.event_bus {
                let event_tools = crate::event_bridge::EventBusToolHost::discover(
                    session_id,
                    bus.clone(),
                    tool_principal.clone(),
                )
                .await
                .with_workspace_root(effective_workspace_root.clone())
                .with_fs_observations(self.fs_observations.clone());
                for name in event_tools.concurrency_safe_names() {
                    if !dynamic_safe_names.contains(&name) {
                        dynamic_safe_names.push(name);
                    }
                }
                composite = composite.with_provider(Arc::new(event_tools));
            }
            composite = composite.with_provider(Arc::new(SessionQueryTools::for_tenant(
                Arc::clone(&self.persistence),
                session_tenant_id,
            )));
        } else {
            for provider in self.all_tool_providers() {
                composite = composite.with_provider(provider);
            }
            composite = composite
                .with_provider(Arc::new(OrchestrationTools::new(
                    session_id,
                    self.goals.clone(),
                    self.jobs.clone(),
                    self.schedules.clone(),
                )))
                .with_provider(Arc::new(PlanTodoTools::new(
                    session_id,
                    self.plans.clone(),
                    self.todos.clone(),
                )))
                .with_provider(Arc::new(SkillTools::new(self.skills.clone())))
                .with_provider(Arc::new(DeliverablesTools::new(
                    session_id,
                    self.deliverables.clone(),
                )))
                .with_provider(Arc::new(SessionQueryTools::for_tenant(
                    Arc::clone(&self.persistence),
                    session_tenant_id,
                )))
                .with_provider(Arc::clone(&coordination) as Arc<dyn ToolHost>);
            if let Some(bus) = &self.event_bus {
                let event_tools = crate::event_bridge::EventBusToolHost::discover(
                    session_id,
                    bus.clone(),
                    tool_principal.clone(),
                )
                .await
                .with_workspace_root(effective_workspace_root.clone())
                .with_fs_observations(self.fs_observations.clone());
                for name in event_tools.concurrency_safe_names() {
                    if !dynamic_safe_names.contains(&name) {
                        dynamic_safe_names.push(name);
                    }
                }
                composite = composite.with_provider(Arc::new(event_tools));
            }
        }
        if let Some(spill) = &self.spill {
            composite = composite.with_spill(Arc::clone(spill));
        }
        if let Some(ptc) = &self.ptc {
            composite = composite.with_ptc(Arc::clone(ptc));
        }
        let composite = Arc::new(composite);

        let safe_refs: Vec<&str> = dynamic_safe_names.iter().map(String::as_str).collect();
        let tool_step = composite.build_tool_step(&safe_refs)?;

        let current_model = Arc::clone(self.model.get().as_ref());
        let (current_provider, current_default_model) = self.provider_model.get().as_ref().clone();
        let current_supervisor = self.supervisor.get().as_ref().clone();
        let current_use_llm_compaction = *self.use_llm_compaction.get();

        let model_name = if preset.model == "inherit" || preset.model.trim().is_empty() {
            current_default_model
        } else {
            preset.model.clone()
        };

        let header = EpochHeader {
            provider: current_provider,
            model: model_name,
            reasoning_effort: None,
            max_tokens: preset.max_tokens,
            tool_names: tool_step.tool_names(),
        };

        let summarizer: Arc<dyn CompactionSummarizerPort> = if current_use_llm_compaction {
            Arc::new(PrefixReusingLlmSummarizer {
                model: Arc::clone(&current_model),
                header: header.clone(),
                tools: tool_step.definitions(),
            })
        } else {
            Arc::new(ExtractiveCompactionSummarizer)
        };

        let image_authority = self.attachments.as_ref().map(|store| {
            Arc::new(LocalImageOffloadAuthority::new(Arc::clone(store)))
                as Arc<dyn agistack_core::agent::image_offload::ImageOffloadAuthority>
        });

        let compaction_seam = Arc::new(CompactionSeam {
            policy: self.config.compaction.clone(),
            meter: Arc::clone(&slot.token_meter)
                as Arc<dyn agistack_core::agent::compaction_seam::TokenMeterPort>,
            summarizer,
            spills: self.spill.clone(),
            image_authority,
            provider: header.provider.clone(),
            model: header.model.clone(),
            generation_digest: "harness-v2".into(),
        });

        let journal = SyncedSessionJournal::new(Arc::clone(&turn_persistence), persisted_len);
        let broadcasted_len = Arc::new(AtomicUsize::new(persisted_len));
        let broadcast_hook = BroadcastLoopHook {
            session_id: session_id.to_string(),
            tenant_id: broadcast_tenant.clone(),
            tool_principal,
            tx: self.events_tx.clone(),
            journal: journal.clone(),
            broadcasted_len: Arc::clone(&broadcasted_len),
            goals: self.goals.clone(),
            skills: self.skills.clone(),
            event_bus: self.event_bus.clone(),
            event_bus_only: self.event_bus_only_tools,
            last_reminder_hash: Arc::clone(&slot.last_reminder_hash),
            pending_steers: Arc::clone(&slot.pending_steers),
            projections: Arc::clone(&slot.projections),
            composite: Arc::clone(&composite),
            coordination: Arc::clone(&coordination),
        };
        let hook = CompactionLoopHook::new(
            broadcast_hook,
            compaction_seam,
            journal.clone(),
            Arc::new(SystemClock),
        );

        let driver = AgentLoopDriver {
            model: current_model.as_ref(),
            tools: composite.as_ref(),
            pipeline: self.pipeline.as_ref(),
            spill: self.spill.as_deref(),
            hooks: &hook,
            clock: &SystemClock,
            supervisor: current_supervisor.as_deref(),
            max_steps_per_turn: preset.max_iterations.min(self.config.max_steps_per_turn),
        };

        let budget = CostBudget::rounds(preset.max_iterations as u64);
        let turn_res = driver
            .run_turn_controlled(
                &mut session,
                turn,
                &header,
                &tool_step,
                budget,
                Some(cancel),
                self.config.max_parallel_tool_calls,
                "harness-v2",
            )
            .await;

        // Drain any steer that arrived right as the turn finished so nothing is lost
        // when `slot.lock` is released.
        let stragglers: Vec<QueuedInput> = {
            let mut guard = slot.pending_steers.lock().await;
            std::mem::take(&mut *guard)
        };
        if !stragglers.is_empty() {
            let end_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
            for input in stragglers {
                let _ = enqueue_session_input(&mut session, InboxTarget::NextStep, input, end_ms);
            }
        }

        // Sync already-flushed lengths (mid-turn progress/compaction hooks may have flushed) then persist & broadcast tail.
        persisted_len = journal.persisted_len();
        let already_broadcasted = broadcasted_len.swap(session.events().len(), Ordering::SeqCst);
        self.flush_and_broadcast(
            slot,
            &session,
            FlushBroadcast {
                session_id,
                already_persisted: persisted_len,
                already_broadcasted,
                expected_tenant: verified_tenant.as_deref(),
                broadcast_tenant: broadcast_tenant.as_deref(),
            },
        )
        .await?;

        turn_res
    }

    async fn flush_and_broadcast(
        &self,
        slot: &SessionSlot,
        session: &SessionLog,
        ctx: FlushBroadcast<'_>,
    ) -> CoreResult<()> {
        let events = session.events();
        if ctx.already_persisted < events.len() {
            let delta = &events[ctx.already_persisted..];
            if let Some(expected) = ctx.expected_tenant {
                self.persistence
                    .append_events_for_tenant(ctx.session_id, expected, delta)
                    .await?;
            } else {
                self.persistence
                    .append_events(ctx.session_id, delta)
                    .await?;
            }
        } else if let Some(expected) = ctx.expected_tenant {
            let _ = self.verify_session_tenant(ctx.session_id, expected).await?;
        }
        let stamped_tenant = ctx
            .expected_tenant
            .map(normalize_tenant_id)
            .or_else(|| ctx.broadcast_tenant.map(normalize_tenant_id));
        if ctx.already_broadcasted < events.len() {
            for ev in &events[ctx.already_broadcasted..] {
                let _ = self.events_tx.send(HarnessEvent::SessionEvent {
                    session_id: ctx.session_id.to_string(),
                    tenant_id: stamped_tenant.clone(),
                    event: ev.clone(),
                });
            }
        }
        let snap_res = {
            let mut reg = slot.projections.lock().await;
            reg.snapshot(session)
        };
        if let Ok(snap) = snap_res {
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: ctx.session_id.to_string(),
                tenant_id: stamped_tenant,
                snapshot: snap,
            });
        }
        Ok(())
    }
}

struct GuardrailDeps {
    preset: Arc<Volatile<PermissionPreset>>,
    approvals: ApprovalLedger,
    fs_observations: crate::fs_observation::FsObservationPolicy,
    timeout_ms: Arc<Volatile<u64>>,
    plans: Option<PlanService>,
    event_bus: Option<agistack_runtime::HostEventBus>,
    persistence: Arc<dyn SessionPersistencePort>,
}

fn attach_guardrails(pipeline: &mut ToolExecutionPipeline, deps: GuardrailDeps) {
    if let Some(plan_svc) = deps.plans {
        pipeline.add_pre_policy(Arc::new(PlanModePolicy::new(plan_svc)));
    }
    if let Some(bus) = deps.event_bus {
        pipeline.add_pre_policy(Arc::new(
            crate::event_bridge::EventBusToolPolicy::with_persistence(bus, deps.persistence),
        ));
    }
    pipeline.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        deps.preset,
        deps.approvals,
    )));
    pipeline.add_pre_policy(Arc::new(deps.fs_observations.clone()));
    pipeline.add_around_middleware(Arc::new(TimeoutAroundMiddleware::new(deps.timeout_ms)));
    pipeline.add_around_middleware(Arc::new(deps.fs_observations));
    pipeline.add_post_policy(Arc::new(RepeatToolReminderPolicy::new(2)));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use agistack_adapters_mem::InMemorySessionPersistence;
    use agistack_core::agent::loop_driver::ModelStepOutput;
    use agistack_core::agent::session::{
        CompactStreamFrame, DerivedModelMessage, StopReason, TokenUsage, ToolCallSpec,
        TurnEndReason,
    };
    use agistack_ptc_wasm::WasmtimePtcRuntime;

    struct EchoToolHost;
    #[async_trait]
    impl ToolHost for EchoToolHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["echo".into()]
        }
        fn tool_definition(
            &self,
            name: &str,
        ) -> Option<agistack_core::tool_definition::ToolDefinition> {
            (name == "echo").then(|| {
                agistack_core::tool_definition::ToolDefinition::new(
                    "echo",
                    "Echo text",
                    serde_json::json!({"type":"object","properties":{"msg":{"type":"string"}}}),
                )
            })
        }
        async fn call(&self, _tool: &str, input_json: &str) -> CoreResult<String> {
            Ok(input_json.to_string())
        }
    }

    struct PtcCallingModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for PtcCallingModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let step = self.0.fetch_add(1, Ordering::Relaxed);
            if step == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "ptc-1".into(),
                        name: "run_code".into(),
                        raw_arguments: serde_json::json!({
                            "program_id": "prog-1",
                            "source": "const r = await tools.echo({ msg: 'from-wasm' }); return { echoed: r };"
                        })
                        .to_string(),
                    }],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 40,
                        completion_tokens: 20,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    stop_reason: Some(StopReason::ToolUse),
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "PTC completed cleanly.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![CompactStreamFrame::TextDelta {
                        text: "PTC completed cleanly.".into(),
                    }],
                    usage: Some(TokenUsage {
                        prompt_tokens: 60,
                        completion_tokens: 10,
                        cached_tokens: 30,
                        cache_write_tokens: 0,
                    }),
                    stop_reason: Some(StopReason::EndTurn),
                })
            }
        }
    }

    #[tokio::test]
    async fn harness_executes_quickjs_ptc_and_broadcasts_canonical_three_frames() {
        let store = Arc::new(InMemorySessionPersistence::new());
        let model = Arc::new(PtcCallingModel(AtomicUsize::new(0)));
        let cfg = HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        };

        let harness = HarnessRuntime::new(cfg, store, model)
            .with_tool_provider(Arc::new(EchoToolHost))
            .with_ptc(Arc::new(WasmtimePtcRuntime::new()));

        let mut rx = harness.subscribe();
        let res = harness
            .send_message("sess-ptc-1", "run echo in wasm", None)
            .await
            .unwrap();

        assert_eq!(res.reason, TurnEndReason::Completed);
        assert_eq!(res.final_text.as_deref(), Some("PTC completed cleanly."));

        let snap = harness.snapshot("sess-ptc-1").await.unwrap();
        assert_eq!(snap.tool_cards.len(), 1);
        assert_eq!(snap.tool_cards[0].name, "run_code");
        assert!(!snap.tool_cards[0].is_error);

        let mut saw_event = false;
        let mut saw_stream = false;
        let mut saw_proj = false;
        let mut seen_seqs = std::collections::BTreeSet::new();
        let mut saw_step1_result_before_step2_stream = false;
        let mut saw_step1_tool_result = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                HarnessEvent::SessionEvent { event, .. } => {
                    saw_event = true;
                    assert!(
                        seen_seqs.insert(event.seq),
                        "duplicate session event seq {} broadcast",
                        event.seq
                    );
                    if matches!(
                        event.payload,
                        SessionEventPayload::ToolResult { step: 1, .. }
                    ) {
                        saw_step1_tool_result = true;
                    }
                }
                HarnessEvent::StreamFrame { frame, .. } => {
                    saw_stream = true;
                    if matches!(
                        frame,
                        agistack_core::agent::projections::AssistantStreamFrame::Start {
                            step: 2,
                            ..
                        }
                    ) && saw_step1_tool_result
                    {
                        saw_step1_result_before_step2_stream = true;
                    }
                }
                HarnessEvent::Projection { .. } => saw_proj = true,
            }
        }
        assert!(saw_event && saw_stream && saw_proj);
        assert!(
            saw_step1_result_before_step2_stream,
            "step 1 ToolResult must be broadcast before step 2 streaming begins"
        );
    }

    #[tokio::test]
    async fn live_steer_message_injects_mid_turn_without_deadlocking_slot_lock() {
        struct SteerableModel {
            step: AtomicUsize,
            step1_entered: Arc<tokio::sync::Notify>,
            release_step1: Arc<tokio::sync::Notify>,
            saw_steer_in_step2: Arc<std::sync::atomic::AtomicBool>,
        }

        #[async_trait]
        impl SurfaceModelPort for SteerableModel {
            async fn generate_step(
                &self,
                _header: &EpochHeader,
                messages: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                let n = self.step.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    self.step1_entered.notify_one();
                    self.release_step1.notified().await;
                    Ok(ModelStepOutput {
                        content: vec![ContentBlock::Text {
                            text: "step 1 reply".into(),
                        }],
                        tool_calls: vec![],
                        stream: vec![],
                        usage: Some(TokenUsage {
                            prompt_tokens: 100,
                            completion_tokens: 20,
                            cached_tokens: 0,
                            cache_write_tokens: 0,
                        }),
                        stop_reason: Some(StopReason::EndTurn),
                    })
                } else {
                    let has_steer = messages.iter().any(|m| {
                        m.content.iter().any(|b| match b {
                            ContentBlock::Text { text } => text.contains("pivot to rust"),
                            _ => false,
                        })
                    });
                    self.saw_steer_in_step2.store(has_steer, Ordering::SeqCst);
                    Ok(ModelStepOutput {
                        content: vec![ContentBlock::Text {
                            text: "steered step 2 reply".into(),
                        }],
                        tool_calls: vec![],
                        stream: vec![],
                        usage: Some(TokenUsage {
                            prompt_tokens: 140,
                            completion_tokens: 25,
                            cached_tokens: 0,
                            cache_write_tokens: 0,
                        }),
                        stop_reason: Some(StopReason::EndTurn),
                    })
                }
            }
        }

        let step1_entered = Arc::new(tokio::sync::Notify::new());
        let release_step1 = Arc::new(tokio::sync::Notify::new());
        let saw_steer = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let model = Arc::new(SteerableModel {
            step: AtomicUsize::new(0),
            step1_entered: Arc::clone(&step1_entered),
            release_step1: Arc::clone(&release_step1),
            saw_steer_in_step2: Arc::clone(&saw_steer),
        });
        let store = Arc::new(InMemorySessionPersistence::new());
        let cfg = HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        };
        let harness = Arc::new(HarnessRuntime::new(cfg, store, model));

        let rt_turn = Arc::clone(&harness);
        let turn_handle =
            tokio::spawn(async move { rt_turn.send_message("sess-steer-1", "start", None).await });

        step1_entered.notified().await;
        // Must complete immediately even while turn holds `slot.lock`!
        tokio::time::timeout(
            Duration::from_secs(2),
            harness.steer_message("sess-steer-1", "pivot to rust"),
        )
        .await
        .expect("steer_message must not deadlock against active turn")
        .unwrap();

        release_step1.notify_one();
        let res = turn_handle.await.unwrap().unwrap();
        assert_eq!(res.reason, TurnEndReason::Completed);
        assert_eq!(res.steps_executed, 2);
        assert!(
            saw_steer.load(Ordering::SeqCst),
            "step 2 must receive the mid-turn steer message"
        );
        assert_eq!(res.final_text.as_deref(), Some("steered step 2 reply"));
    }

    #[tokio::test]
    async fn with_event_bus_false_orders_event_bus_policy_before_permission_and_fs_observation() {
        use agistack_core::agent::tool_pipeline::{ToolRiskMetadata, ToolStep};
        use agistack_core::tool_definition::ToolDefinition;
        use agistack_runtime::{EffectStack, HostEventBus};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("exist.txt"), "hello").unwrap();

        let bus = HostEventBus::new();
        let effects = EffectStack::new();
        bus.intercept(
            crate::event_contracts::TOPIC_TOOLS_PIPELINE,
            10,
            Arc::new(|mut env, _next| {
                Box::pin(async move {
                    env.payload["denied_code"] = serde_json::json!("PLAN_MODE_ACTIVE");
                    env.payload["denied_reason"] = serde_json::json!("blocked by event bus guard");
                    Ok(env.payload)
                })
            }),
            &effects,
        );

        struct NoopModel;
        #[async_trait]
        impl SurfaceModelPort for NoopModel {
            async fn generate_step(
                &self,
                _header: &EpochHeader,
                _messages: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text { text: "ok".into() }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                })
            }
        }

        let store = Arc::new(InMemorySessionPersistence::new());
        let cfg = HarnessConfig {
            default_permission_preset: PermissionPreset::ReadOnly,
            default_workspace_root: Some(dir.path().to_path_buf()),
            ..HarnessConfig::default()
        };
        let rt = HarnessRuntime::new(cfg, Arc::clone(&store) as _, Arc::new(NoopModel))
            .with_event_bus(bus, false);
        rt.create_session_header_if_absent_for_tenant("s-eb-order", "default", None, None, None)
            .await
            .unwrap();

        let step = ToolStep::from_definitions(
            vec![ToolDefinition::new("write", "write", serde_json::json!({}))],
            &[],
        )
        .with_risk("write", ToolRiskMetadata::workspace_write());

        struct NoopHost;
        #[async_trait]
        impl ToolHost for NoopHost {
            fn list_tools(&self) -> Vec<String> {
                vec!["write".into()]
            }
            async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
                Ok("{}".into())
            }
        }

        let res = rt
            .pipeline
            .execute_call(
                "s-eb-order",
                &ToolCallSpec {
                    call_id: "c1".into(),
                    name: "write".into(),
                    raw_arguments: serde_json::json!({"path":"exist.txt","content":"new"})
                        .to_string(),
                },
                &step,
                &NoopHost,
                None,
                None,
            )
            .await;
        assert!(res.is_error);
        assert_eq!(res.error.unwrap().code, "PLAN_MODE_ACTIVE");
    }
}
