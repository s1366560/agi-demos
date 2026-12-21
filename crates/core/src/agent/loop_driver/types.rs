//! Public types, hook traits, and step-provider interfaces for `AgentLoopDriver`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::doom_loop::CostBudget;
use crate::agent::projections::AssistantStreamFrame;
use crate::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader,
    QueuedInput, SessionLog, SessionSeq, StopReason, TokenUsage, ToolCallSpec, TurnEndReason,
};
use crate::agent::tool_pipeline::ToolStep;
use crate::ports::{CoreError, CoreResult};
use crate::tool_definition::ToolDefinition;

use super::cancel::LoopCancellation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepErrorRecovery {
    Retry,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStepAdmission {
    Enter {
        rewritten_batch: Option<Vec<QueuedInput>>,
        starts_series: bool,
    },
    Reject {
        reason: Option<String>,
    },
}

impl PreStepAdmission {
    pub fn enter() -> Self {
        Self::Enter {
            rewritten_batch: None,
            starts_series: false,
        }
    }

    pub fn replace(batch: Vec<QueuedInput>, starts_series: bool) -> Self {
        Self::Enter {
            rewritten_batch: Some(batch),
            starts_series,
        }
    }

    pub fn reject(reason: Option<String>) -> Self {
        Self::Reject { reason }
    }
}

/// Per-step provider resolving the active `ToolStep` before each model step so dynamic
/// plugin mounts/toggles and risk metadata refresh cleanly between steps.
#[async_trait]
pub trait ToolStepProvider: Send + Sync {
    /// A native provider may yield a fully persisted step for replacement.
    /// Returning false closes this turn without dispatching another model.
    async fn before_step_checkpoint(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<bool> {
        Ok(true)
    }

    /// Return None on stop. Providers that persist a checkpoint must finish
    /// the transaction before racing discovery against the cancellation.
    async fn discover_with_cancel(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<Option<ToolStep>> {
        let discovery = self.resolve_tool_step(session, turn, step);
        match cancel {
            Some(token) => token.until_cancelled(discovery).await.transpose(),
            None => discovery.await.map(Some),
        }
    }

    async fn resolve_tool_step(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<ToolStep>;
}

/// Fixed `ToolStepProvider` returning a clone of a pre-frozen `ToolStep`.
pub struct StaticToolStepProvider<'a>(pub &'a ToolStep);

#[async_trait]
impl ToolStepProvider for StaticToolStepProvider<'_> {
    async fn resolve_tool_step(
        &self,
        _session: &SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<ToolStep> {
        Ok(self.0.clone())
    }
}

/// Structured execution options for `AgentLoopDriver::run_turn_with_options`.
pub struct TurnRunOptions<'a> {
    pub turn: u32,
    pub header: &'a EpochHeader,
    pub tool_step_provider: &'a dyn ToolStepProvider,
    pub budget: CostBudget,
    pub cancel: Option<&'a LoopCancellation>,
    pub max_parallel_tool_calls: usize,
    pub generation_digest: &'a str,
    pub context_window: Option<u64>,
}

#[async_trait]
pub trait LoopHookPort: Send + Sync {
    /// Optional host-only capability for independently verifying effects.
    fn effect_authority(&self) -> Option<&dyn super::EffectAuthority> {
        None
    }

    /// Recheck live grants immediately before each attempt, including after backoff.
    fn check_model_attempt(&self) -> CoreResult<()> {
        Ok(())
    }

    async fn on_pre_step(
        &self,
        _session: &SessionLog,
        _turn: u32,
        _step: u32,
        _batch: &[QueuedInput],
        _tool_step: &ToolStep,
    ) -> CoreResult<PreStepAdmission> {
        Ok(PreStepAdmission::enter())
    }

    /// Mutable pre-model hook invoked right before `derive_messages()` (e.g.
    /// two-stage token-pressure compaction via `CompactionSeam` and runtime reminders).
    async fn on_before_model(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }

    /// Invoked immediately after Stage-2 compaction commits a replacement summary
    /// so hosts can persist an updated `ProjectionCheckpoint` right away.
    async fn on_compaction_committed(
        &self,
        _session: &SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }

    /// Transient model stream frame observer (`start | chunk | end`).
    fn on_stream_frame(&self, _frame: &AssistantStreamFrame) {}

    /// Recovery waterfall invoked after a failed model step logs `AssistantAttempt`.
    /// Returning `Retry` (e.g. after overflow compaction advances surface) retries
    /// within the open step without re-claiming user input.
    async fn on_request_error(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
        _error: &CoreError,
    ) -> CoreResult<StepErrorRecovery> {
        Ok(StepErrorRecovery::Fail)
    }

    /// Invoked immediately after an `AssistantMessage` is appended to `SessionLog`
    /// so hosts can calibrate provider-usage token meters and drain live mid-turn
    /// steer messages before tool execution or turn completion.
    async fn on_after_model(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }

    /// Invoked immediately after a step's tool batch finishes and before `StepEnd`
    /// (enables in-step `ToolPtcDispatch` and subagent/team event persistence before `TurnEnd`).
    async fn on_after_tool_batch(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }

    /// Return `Some(injected_prompt)` to prevent turn completion and request another step.
    async fn on_turn_stopping(
        &self,
        _session: &SessionLog,
        _turn: u32,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }

    /// Invoked after durable turn/step milestones (`UserMessage`, `AssistantMessage`+`ToolCall`,
    /// `ToolResult`+`StepEnd`) so hosts can flush and broadcast events incrementally during a turn.
    async fn on_session_progress(
        &self,
        _session: &SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }
}

pub struct NoopLoopHook;
#[async_trait]
impl LoopHookPort for NoopLoopHook {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopTurnResult {
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: TurnEndReason,
    pub final_text: Option<String>,
}

/// Full structured request handed to `SurfaceModelPort::stream_step`.
#[derive(Debug, Clone)]
pub struct ModelStepRequest<'a> {
    pub header: &'a EpochHeader,
    pub messages: &'a [DerivedModelMessage],
    pub tools: &'a [ToolDefinition],
    pub cache_hints: Vec<CacheControlHint>,
    pub turn: u32,
    pub step: u32,
}

/// Actual provider/model/context window selected for a step (e.g. by `AutoBroker`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedModelRoute {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelStepOutput {
    pub content: Vec<ContentBlock>,
    pub tool_calls: Vec<ToolCallSpec>,
    pub stream: Vec<CompactStreamFrame>,
    pub usage: Option<TokenUsage>,
    pub stop_reason: Option<StopReason>,
    pub resolved_route: Option<ResolvedModelRoute>,
}

impl ModelStepOutput {
    pub fn with_resolved_route(mut self, route: ResolvedModelRoute) -> Self {
        self.resolved_route = Some(route);
        self
    }
}

/// Broker state confined to the current request, not an authorization grant.
#[derive(Default)]
pub struct StepRoute {
    pub target_id: std::sync::Mutex<Option<String>>,
    pub partial_decision: std::sync::atomic::AtomicBool,
    /// Last actual input on the current surface, excluding injected runtime reminders.
    /// This sequence is internal and never included in a provider payload.
    pub last_input_seq: Option<SessionSeq>,
    /// A supervisor may reuse only the target selected by its original generation.
    pub supervisor_target: Option<crate::agent::session::RequestContext>,
}

#[async_trait]
pub trait SurfaceModelPort: Send + Sync {
    /// Stable, credential-free endpoint identity for checking a fenced successor.
    /// Implementations without a verifiable identity must not invent one.
    fn supervision_binding(&self) -> Option<String> {
        None
    }

    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput>;

    /// The slot belongs to exactly one logical step. Never cache by step
    /// number alone as those are shared across tenants and sessions.
    async fn stream_attempt(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
    ) -> CoreResult<ModelStepOutput> {
        if route.supervisor_target.as_ref().is_some_and(|target| {
            target.provider != request.header.provider || target.model != request.header.model
        }) {
            return Err(CoreError::Llm("SUPERVISOR_ROUTE_UNAVAILABLE".into()));
        }
        self.stream_step(request, on_frame, cancel).await
    }

    /// Native live-streaming model step receiving declared `ToolDefinition`s,
    /// prompt cache hints, a real-time frame callback, and cooperative cancel.
    async fn stream_step(
        &self,
        request: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled("ABORTED: model step cancelled".into()));
        }
        let out = self.generate_step(request.header, request.messages).await?;
        for delta in &out.stream {
            on_frame(delta.clone());
        }
        Ok(out)
    }
}
