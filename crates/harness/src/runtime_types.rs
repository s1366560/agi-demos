//! Canonical harness wire events, runtime configuration, per-session locking
//! slots, and in-step `BroadcastLoopHook` (extracted to keep `session_actor.rs`
//! focused and concise).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_core::agent::compaction_seam::{
    AnchoredTokenMeter, CompactionPolicy, SyncedSessionJournal,
};
use agistack_core::agent::loop_driver::{
    LoopCancellation, LoopHookPort, PreStepAdmission, StepErrorRecovery,
};
use agistack_core::agent::projections::{
    enqueue_session_input, AssistantStreamFrame, SessionProjectionRegistry,
    SessionProjectionsSnapshot,
};
use agistack_core::agent::ptc::record_ptc_dispatches;
use agistack_core::agent::session::{
    ContentBlock, InboxTarget, MessageSource, QueuedInput, SessionEventEnvelope,
    SessionEventPayload, SessionLog, SurfaceOp,
};
use agistack_core::ports::{Clock, CoreError, CoreResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

use crate::composite_tools::CompositeToolHost;
use crate::guards::PermissionPreset;
use crate::orchestration::GoalService;
use crate::skills::SkillCatalog;
use crate::subagent_tools::CoordinationTools;

/// The ONLY 3 canonical wire event frames emitted by the unified AGI Stack harness
/// (zero legacy 171-event `ws_compat` bridge).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "wire", rename_all = "snake_case")]
pub enum HarnessEvent {
    SessionEvent {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        event: SessionEventEnvelope,
    },
    StreamFrame {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        frame: AssistantStreamFrame,
    },
    Projection {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tenant_id: Option<String>,
        snapshot: SessionProjectionsSnapshot,
    },
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// Configuration for [`crate::HarnessRuntime`].
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    pub default_provider: String,
    pub default_model: String,
    pub default_preset_id: String,
    pub default_permission_preset: PermissionPreset,
    pub default_tool_timeout_ms: u64,
    pub max_steps_per_turn: u32,
    pub max_parallel_tool_calls: usize,
    pub compaction: CompactionPolicy,
    pub use_llm_compaction_summarizer: bool,
    pub concurrency_safe_tools: Vec<String>,
    pub default_workspace_root: Option<std::path::PathBuf>,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            default_provider: "openai".into(),
            default_model: "gpt-4o".into(),
            default_preset_id: "builtin:all-access".into(),
            default_permission_preset: PermissionPreset::FullAccess,
            default_tool_timeout_ms: 30_000,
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
                "team_task_list".into(),
                "memory_search".into(),
                "graph_query".into(),
                "todo_read".into(),
                "load_skill".into(),
                "read_skill_resource".into(),
                "session_search".into(),
                "plugin_market".into(),
                "runtime_inspect".into(),
            ],
            default_workspace_root: None,
        }
    }
}

pub(crate) struct SessionSlot {
    pub lock: Arc<Mutex<()>>,
    pub cancel: Arc<Mutex<Option<LoopCancellation>>>,
    pub active_tenant: Arc<std::sync::Mutex<Option<String>>>,
    pub last_reminder_hash: Arc<Mutex<Option<String>>>,
    pub pending_steers: Arc<Mutex<Vec<QueuedInput>>>,
    pub token_meter: Arc<AnchoredTokenMeter>,
    pub projections: Arc<Mutex<SessionProjectionRegistry>>,
}

impl SessionSlot {
    pub fn new() -> Self {
        Self {
            lock: Arc::new(Mutex::new(())),
            cancel: Arc::new(Mutex::new(None)),
            active_tenant: Arc::new(std::sync::Mutex::new(None)),
            last_reminder_hash: Arc::new(Mutex::new(None)),
            pending_steers: Arc::new(Mutex::new(Vec::new())),
            token_meter: Arc::new(AnchoredTokenMeter::new()),
            projections: Arc::new(Mutex::new(SessionProjectionRegistry::new())),
        }
    }
}

pub(crate) struct BroadcastLoopHook {
    pub session_id: String,
    pub tenant_id: Option<String>,
    pub tool_principal: agistack_runtime::PrincipalContext,
    pub tx: broadcast::Sender<HarnessEvent>,
    pub journal: SyncedSessionJournal,
    pub broadcasted_len: Arc<AtomicUsize>,
    pub goals: GoalService,
    pub skills: SkillCatalog,
    pub event_bus: Option<agistack_runtime::HostEventBus>,
    pub event_bus_only: bool,
    pub last_reminder_hash: Arc<Mutex<Option<String>>>,
    pub pending_steers: Arc<Mutex<Vec<QueuedInput>>>,
    pub projections: Arc<Mutex<SessionProjectionRegistry>>,
    pub composite: Arc<CompositeToolHost>,
    pub coordination: Arc<CoordinationTools>,
}

impl BroadcastLoopHook {
    async fn drain_pending_steers(&self, session: &mut SessionLog) -> CoreResult<()> {
        let queued: Vec<QueuedInput> = {
            let mut guard = self.pending_steers.lock().await;
            if guard.is_empty() {
                return Ok(());
            }
            std::mem::take(&mut *guard)
        };
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        for input in queued {
            enqueue_session_input(session, InboxTarget::NextStep, input, now_ms)?;
        }
        Ok(())
    }
}

#[async_trait]
impl LoopHookPort for BroadcastLoopHook {
    async fn on_pre_step(&self, _session: &SessionLog, _turn: u32, _step: u32) -> PreStepAdmission {
        PreStepAdmission::Enter
    }

    async fn on_before_model(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        // Sync durable snapshot into CompositeToolHost for spill_read/grep authorization.
        self.composite.update_session_snapshot(session.clone());

        // Emit change-only trailing `<system-reminder>` keeping leading SystemMessage
        // immutable for KV cache reuse.
        let mut sections = Vec::new();
        if self.event_bus_only {
            if let Some(bus) = &self.event_bus {
                sections.extend(
                    crate::event_bridge::collect_event_bus_prompt_sections(
                        bus,
                        &self.session_id,
                        &self.tool_principal,
                        "runtime_reminder",
                        turn,
                        step,
                    )
                    .await,
                );
            }
        } else {
            if let Some(goal) = self.goals.get_goal(&self.session_id) {
                sections.push(format!(
                    "Active Goal: {}\nAcceptance Criteria: {}",
                    goal.title,
                    goal.acceptance_criteria.join("; ")
                ));
            }
            if let Some(skill_index) = self.skills.render_index_reminder() {
                let trimmed = skill_index
                    .trim()
                    .trim_start_matches("<system-reminder>")
                    .trim_end_matches("</system-reminder>")
                    .trim()
                    .to_string();
                if !trimmed.is_empty() {
                    sections.push(trimmed);
                }
            }
            if let Some(bus) = &self.event_bus {
                sections.extend(
                    crate::event_bridge::collect_event_bus_prompt_sections(
                        bus,
                        &self.session_id,
                        &self.tool_principal,
                        "runtime_reminder",
                        turn,
                        step,
                    )
                    .await,
                );
            }
        }
        if !sections.is_empty() {
            let rendered = format!(
                "<system-reminder>\n{}\n</system-reminder>",
                sections.join("\n\n")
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

    async fn on_after_model(
        &self,
        session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        self.drain_pending_steers(session).await
    }

    async fn on_after_tool_batch(
        &self,
        session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        // Record PTC dispatches, TeamTaskUpdated snapshots, and SubagentCatalogAdded
        // strictly inside the step before StepEnd / TurnEnd.
        for (parent_call_id, records) in self.composite.drain_ptc_records() {
            record_ptc_dispatches(session, &parent_call_id, &records, now_ms, "harness-v2")?;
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
        self.drain_pending_steers(session).await?;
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
                let mut reg = self.projections.lock().await;
                reg.snapshot(session)
            };
            if let Ok(snap) = snap_res {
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
