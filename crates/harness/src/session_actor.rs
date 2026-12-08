//! Unified `HarnessRuntime` with per-session `SessionActor` serialization,
//! KV-cache-stable system prompt + change-only `<system-reminder>` projection,
//! two-stage compaction, and 3-frame canonical broadcast events.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_core::agent::compaction::CompactionSummarizerPort;
use agistack_core::agent::compaction_seam::{
    AnchoredTokenMeter, CompactionLoopHook, CompactionPolicy, CompactionSeam,
    ExtractiveCompactionSummarizer, PrefixReusingLlmSummarizer, SyncedSessionJournal,
};
use agistack_core::agent::doom_loop::{CostBudget, SupervisorPort};
use agistack_core::agent::loop_driver::{
    AgentLoopDriver, LoopCancellation, LoopHookPort, LoopTurnResult, PreStepAdmission,
    StepErrorRecovery, SurfaceModelPort,
};
use agistack_core::agent::projections::{
    enqueue_session_input, AssistantStreamFrame, SessionProjectionRegistry,
    SessionProjectionsSnapshot,
};
use agistack_core::agent::ptc::{record_ptc_dispatches, PtcRuntimePort};
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionEventEnvelope,
    SessionEventPayload, SessionHeader, SessionLog, SessionPersistencePort, SurfaceOp,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

use crate::composite_tools::CompositeToolHost;
use crate::orchestration::{GoalService, JobsService, OrchestrationTools, ScheduleService};
use crate::preset::{AgentPreset, PresetCatalog};

/// The ONLY 3 canonical wire event frames emitted by the unified AGI Stack harness
/// (zero legacy 171-event `ws_compat` bridge).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "wire", rename_all = "snake_case")]
pub enum HarnessEvent {
    SessionEvent {
        session_id: String,
        event: SessionEventEnvelope,
    },
    StreamFrame {
        session_id: String,
        frame: AssistantStreamFrame,
    },
    Projection {
        session_id: String,
        snapshot: SessionProjectionsSnapshot,
    },
}

struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// Configuration for [`HarnessRuntime`].
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    pub default_provider: String,
    pub default_model: String,
    pub default_preset_id: String,
    pub max_steps_per_turn: u32,
    pub max_parallel_tool_calls: usize,
    pub compaction: CompactionPolicy,
    pub use_llm_compaction_summarizer: bool,
    pub concurrency_safe_tools: Vec<String>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            default_provider: "openai".into(),
            default_model: "gpt-4o".into(),
            default_preset_id: "builtin:all-access".into(),
            max_steps_per_turn: 32,
            max_parallel_tool_calls: 8,
            compaction: CompactionPolicy::default(),
            use_llm_compaction_summarizer: true,
            concurrency_safe_tools: vec![
                "read".into(),
                "list".into(),
                "glob".into(),
                "grep".into(),
                "lsp".into(),
                "goal_get".into(),
                "jobs_list".into(),
                "schedule_list".into(),
                "memory_search".into(),
                "graph_query".into(),
            ],
        }
    }
}

struct SessionSlot {
    lock: Arc<Mutex<()>>,
    cancel: Arc<Mutex<Option<LoopCancellation>>>,
    last_reminder_hash: Arc<Mutex<Option<String>>>,
}

impl SessionSlot {
    fn new() -> Self {
        Self {
            lock: Arc::new(Mutex::new(())),
            cancel: Arc::new(Mutex::new(None)),
            last_reminder_hash: Arc::new(Mutex::new(None)),
        }
    }
}

struct BroadcastLoopHook {
    session_id: String,
    tx: broadcast::Sender<HarnessEvent>,
    goals: GoalService,
    last_reminder_hash: Arc<Mutex<Option<String>>>,
    composite: Arc<CompositeToolHost>,
}

#[async_trait]
impl LoopHookPort for BroadcastLoopHook {
    async fn on_pre_step(&self, _session: &SessionLog, _turn: u32, _step: u32) -> PreStepAdmission {
        PreStepAdmission::Enter
    }

    async fn on_before_model(
        &self,
        session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        // Sync durable snapshot into CompositeToolHost for spill_read/grep authorization.
        self.composite.update_session_snapshot(session.clone());

        // Emit change-only trailing `<system-reminder>` when active goal changes
        // (keeps leading SystemMessage prefix 100% immutable for KV cache reuse).
        if let Some(goal) = self.goals.get_goal(&self.session_id) {
            let rendered = format!(
                "<system-reminder>\nActive Goal: {}\nAcceptance Criteria: {}\n</system-reminder>",
                goal.title,
                goal.acceptance_criteria.join("; ")
            );
            let mut guard = self.last_reminder_hash.lock().await;
            if guard.as_deref() != Some(rendered.as_str()) {
                *guard = Some(rendered.clone());
                session.append(
                    SessionEventPayload::UserMessage {
                        message_id: format!("reminder-{}", Uuid::new_v4()),
                        content: vec![ContentBlock::Text { text: rendered }],
                        source: MessageSource::Injected {
                            producer: "runtime_reminder".into(),
                        },
                    },
                    chrono::Utc::now().timestamp_millis().max(0) as u64,
                    Some(SurfaceOp::Append),
                    vec![],
                    "harness-v2",
                    false,
                )?;
            }
        }
        Ok(())
    }

    fn on_stream_frame(&self, frame: &AssistantStreamFrame) {
        let _ = self.tx.send(HarnessEvent::StreamFrame {
            session_id: self.session_id.clone(),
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
}

/// Unified AGI Stack Agent Harness powering `--profile cloud|desktop|headless|acp`.
pub struct HarnessRuntime {
    config: HarnessConfig,
    persistence: Arc<dyn SessionPersistencePort>,
    model: Arc<dyn SurfaceModelPort>,
    spill: Option<Arc<dyn SpillStorePort>>,
    ptc: Option<Arc<dyn PtcRuntimePort>>,
    supervisor: Option<Arc<dyn SupervisorPort>>,
    tool_providers: Vec<Arc<dyn ToolHost>>,
    pipeline: Arc<ToolExecutionPipeline>,
    presets: Arc<PresetCatalog>,
    goals: GoalService,
    jobs: JobsService,
    schedules: ScheduleService,
    events_tx: broadcast::Sender<HarnessEvent>,
    slots: Mutex<BTreeMap<String, Arc<SessionSlot>>>,
}

impl HarnessRuntime {
    pub fn new(
        config: HarnessConfig,
        persistence: Arc<dyn SessionPersistencePort>,
        model: Arc<dyn SurfaceModelPort>,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(2048);
        Self {
            config,
            persistence,
            model,
            spill: None,
            ptc: None,
            supervisor: None,
            tool_providers: Vec::new(),
            pipeline: Arc::new(ToolExecutionPipeline::new(SpillPolicyConfig::default())),
            presets: Arc::new(PresetCatalog::builtin_default()),
            goals: GoalService::new(),
            jobs: JobsService::new(),
            schedules: ScheduleService::new(),
            events_tx,
            slots: Mutex::new(BTreeMap::new()),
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

    pub fn with_supervisor(mut self, supervisor: Arc<dyn SupervisorPort>) -> Self {
        self.supervisor = Some(supervisor);
        self
    }

    pub fn with_tool_provider(mut self, host: Arc<dyn ToolHost>) -> Self {
        self.tool_providers.push(host);
        self
    }

    pub fn with_pipeline(mut self, pipeline: Arc<ToolExecutionPipeline>) -> Self {
        self.pipeline = pipeline;
        self
    }

    pub fn with_presets(mut self, presets: Arc<PresetCatalog>) -> Self {
        self.presets = presets;
        self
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

    async fn slot_for(&self, session_id: &str) -> Arc<SessionSlot> {
        let mut guard = self.slots.lock().await;
        Arc::clone(
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(SessionSlot::new())),
        )
    }

    /// Cooperatively cancel an active turn on `session_id`.
    pub async fn cancel_session(&self, session_id: &str) -> bool {
        let slot = self.slot_for(session_id).await;
        let guard = slot.cancel.lock().await;
        if let Some(flag) = guard.as_ref() {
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
        SessionProjectionRegistry::project(&log)
    }

    /// Fork an existing session at its last closed turn boundary.
    pub async fn fork_session(&self, parent_id: &str, child_id: &str) -> CoreResult<SessionLog> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut parent = self.load_session(parent_id).await?;
        let child = parent.fork(child_id, None, now_ms)?;
        self.persistence
            .write_header(&SessionHeader {
                session_id: child_id.to_string(),
                format_version: 3,
                parent_session_id: Some(parent_id.to_string()),
                inherited_event_count: child.inherited_event_count(),
                agent_preset: None,
                title: None,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            })
            .await?;
        self.persistence
            .append_events(child_id, child.events())
            .await?;
        Ok(child)
    }

    /// Enqueue a mid-turn `NextStep` steer message into a session.
    pub async fn steer_message(&self, session_id: &str, text: &str) -> CoreResult<()> {
        let slot = self.slot_for(session_id).await;
        let _guard = slot.lock.lock().await;
        let mut session = self.load_session(session_id).await?;
        let prev_len = session.events().len();
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        enqueue_session_input(
            &mut session,
            InboxTarget::NextStep,
            QueuedInput {
                message_id: format!("steer-{}", Uuid::new_v4()),
                content: vec![ContentBlock::Text {
                    text: text.to_string(),
                }],
                source: MessageSource::User,
            },
            now_ms,
        )?;
        self.flush_and_broadcast(session_id, &session, prev_len)
            .await
    }

    /// Send a user prompt to `session_id` and execute one complete agent turn.
    pub async fn send_message(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> CoreResult<LoopTurnResult> {
        let slot = self.slot_for(session_id).await;
        let _turn_guard = slot.lock.lock().await;

        let cancel = LoopCancellation::new();
        {
            *slot.cancel.lock().await = Some(cancel.clone());
        }

        let result = self
            .run_locked_turn(session_id, prompt, preset_id, &slot, &cancel)
            .await;

        {
            *slot.cancel.lock().await = None;
        }
        result
    }

    async fn run_locked_turn(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        slot: &SessionSlot,
        cancel: &LoopCancellation,
    ) -> CoreResult<LoopTurnResult> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let preset = preset_id
            .and_then(|id| self.presets.get(id))
            .or_else(|| self.presets.get(&self.config.default_preset_id))
            .cloned()
            .unwrap_or_else(AgentPreset::fallback_default);

        let mut session = self.load_session(session_id).await?;
        let mut persisted_len = session.events().len();

        // Write static SystemMessage ONCE at seq 0 for KV-cache prefix stability.
        if session.next_seq() == 0 && !preset.system_prompt.trim().is_empty() {
            let _ = self
                .persistence
                .write_header(&SessionHeader {
                    session_id: session_id.to_string(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: Some(preset.id.clone()),
                    title: Some(prompt.chars().take(80).collect()),
                    created_at_ms: now_ms,
                    updated_at_ms: now_ms,
                })
                .await;
            session.append(
                SessionEventPayload::SystemMessage {
                    turn: 0,
                    step: 0,
                    content: vec![ContentBlock::Text {
                        text: preset.system_prompt.clone(),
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

        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("msg-{}", Uuid::new_v4()),
                content: vec![ContentBlock::Text {
                    text: prompt.to_string(),
                }],
                source: MessageSource::User,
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

        let mut composite =
            CompositeToolHost::new(session_id, session.clone(), Arc::clone(&self.pipeline))
                .with_allowed_patterns(preset.allowed_tools.clone());

        for provider in &self.tool_providers {
            composite = composite.with_provider(Arc::clone(provider));
        }
        composite = composite.with_provider(Arc::new(OrchestrationTools::new(
            session_id,
            self.goals.clone(),
            self.jobs.clone(),
            self.schedules.clone(),
        )));
        if let Some(spill) = &self.spill {
            composite = composite.with_spill(Arc::clone(spill));
        }
        if let Some(ptc) = &self.ptc {
            composite = composite.with_ptc(Arc::clone(ptc));
        }
        let composite = Arc::new(composite);

        let safe_refs: Vec<&str> = self
            .config
            .concurrency_safe_tools
            .iter()
            .map(String::as_str)
            .collect();
        let tool_step = composite.build_tool_step(&safe_refs)?;

        let model_name = if preset.model == "inherit" || preset.model.trim().is_empty() {
            self.config.default_model.clone()
        } else {
            preset.model.clone()
        };

        let header = EpochHeader {
            provider: self.config.default_provider.clone(),
            model: model_name.clone(),
            reasoning_effort: None,
            max_tokens: preset.max_tokens,
            tool_names: tool_step.tool_names(),
        };

        let summarizer: Arc<dyn CompactionSummarizerPort> =
            if self.config.use_llm_compaction_summarizer {
                Arc::new(PrefixReusingLlmSummarizer {
                    model: Arc::clone(&self.model),
                    header: header.clone(),
                })
            } else {
                Arc::new(ExtractiveCompactionSummarizer)
            };

        let compaction_seam = Arc::new(CompactionSeam {
            policy: self.config.compaction.clone(),
            meter: Arc::new(AnchoredTokenMeter::new()),
            summarizer,
            spills: self.spill.clone(),
            image_authority: None,
            provider: header.provider.clone(),
            model: header.model.clone(),
            generation_digest: "harness-v2".into(),
        });

        let journal = SyncedSessionJournal::new(Arc::clone(&self.persistence), persisted_len);
        let broadcast_hook = BroadcastLoopHook {
            session_id: session_id.to_string(),
            tx: self.events_tx.clone(),
            goals: self.goals.clone(),
            last_reminder_hash: Arc::clone(&slot.last_reminder_hash),
            composite: Arc::clone(&composite),
        };
        let hook = CompactionLoopHook::new(
            broadcast_hook,
            compaction_seam,
            journal.clone(),
            Arc::new(SystemClock),
        );

        let driver = AgentLoopDriver {
            model: self.model.as_ref(),
            tools: composite.as_ref(),
            pipeline: self.pipeline.as_ref(),
            spill: self.spill.as_deref(),
            hooks: &hook,
            clock: &SystemClock,
            supervisor: self.supervisor.as_deref(),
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

        // Flush any PTC audit records captured during this turn before persisting.
        for (parent_call_id, records) in composite.drain_ptc_records() {
            let _ = record_ptc_dispatches(
                &mut session,
                &parent_call_id,
                &records,
                chrono::Utc::now().timestamp_millis().max(0) as u64,
                "harness-v2",
            );
        }

        // Sync already-flushed length (CompactionSeam may have flushed mid-turn) then persist tail.
        persisted_len = journal.persisted_len();
        self.flush_and_broadcast(session_id, &session, persisted_len)
            .await?;

        turn_res
    }

    async fn flush_and_broadcast(
        &self,
        session_id: &str,
        session: &SessionLog,
        already_persisted: usize,
    ) -> CoreResult<()> {
        let events = session.events();
        if already_persisted < events.len() {
            let delta = &events[already_persisted..];
            self.persistence.append_events(session_id, delta).await?;
            for ev in delta {
                let _ = self.events_tx.send(HarnessEvent::SessionEvent {
                    session_id: session_id.to_string(),
                    event: ev.clone(),
                });
            }
        }
        if let Ok(snap) = SessionProjectionRegistry::project(session) {
            let _ = self.events_tx.send(HarnessEvent::Projection {
                session_id: session_id.to_string(),
                snapshot: snap,
            });
        }
        Ok(())
    }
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
        while let Ok(ev) = rx.try_recv() {
            match ev {
                HarnessEvent::SessionEvent { .. } => saw_event = true,
                HarnessEvent::StreamFrame { .. } => saw_stream = true,
                HarnessEvent::Projection { .. } => saw_proj = true,
            }
        }
        assert!(saw_event && saw_stream && saw_proj);
    }
}
