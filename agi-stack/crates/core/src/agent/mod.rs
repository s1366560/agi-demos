//! The agent orchestration layer: ReAct execution + the append-only Plan DAG +
//! the pluggable runtime harness.
//!
//! This is the Rust realization of the "robust · orchestratable · hot-pluggable"
//! quality axes from `06-agent-core-design.md`: [`react::ReActEngine`] gives
//! crash-recoverable round-boundary execution (ADR-0005); [`plan::Plan`] gives
//! declarative, level-triggered orchestration (ADR-0004); [`harness`] makes the
//! *execution loop itself* pluggable (ADR-0008).

pub mod compaction;
pub mod compaction_seam;
pub mod doom_loop;
pub mod events;
pub mod harness;
pub mod hitl_validation;
pub mod image_offload;
pub mod inbox;
pub mod loop_driver;
pub mod orchestrator;
pub mod plan;
pub mod projections;
pub mod ptc;
pub mod react;
pub mod session;
mod session_types;
pub mod spill;
pub mod spill_projection;
pub mod spill_tools;
pub mod subagent;
pub mod team_task_board;
pub mod team_task_commit;
pub mod tool_pipeline;
pub mod types;
pub mod ws_compat;

pub use compaction_seam::{
    is_context_overflow_error, select_balanced_compaction_span, CharEstimateTokenMeter,
    CompactionLoopHook, CompactionPolicy, CompactionSeam, CompactionSeamReport,
    ExtractiveCompactionSummarizer, Stage1Report, SyncedSessionJournal, TokenMeterPort,
};
pub use doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, Health, NextAction, SupervisorPort,
    SupervisorVerdict, TriggerReason,
};
pub use events::{derive_event_id, AgentEventType, EventCategory, EventEnvelope};
pub use harness::{
    EmbeddedHarness, HarnessCtx, HarnessPolicy, HarnessRegistry, OutcomeKind, PreparedAttempt,
    RuntimeHarness, RuntimePlan, SelectionReason, TurnOutcome,
};
pub use loop_driver::{
    drain_agent_inbox_to_session, AgentLoopDriver, LoopCancellation, LoopHookPort, LoopTurnResult,
    ModelStepOutput, NoopLoopHook, PreStepAdmission, StepErrorRecovery, SurfaceModelPort,
};
pub use orchestrator::{MiniOrchestrator, PlanStore, StepOutcome, StepRunner};
pub use plan::{Plan, PlanStep, StepStatus};
pub use projections::{
    claim_session_step_batch, enqueue_session_input, fold_session_inbox, AssistantStreamFrame,
    ProjectionCheckpoint, ProjectionCheckpointRow, ProjectionUnit, PtcDispatchProjection,
    SessionInboxSnapshot, SessionProjectionRegistry, SessionProjectionsSnapshot,
    ToolCardProjection, ToolCardStatus,
};
pub use ptc::{
    cap_ptc_output, record_ptc_dispatches, PtcFailureKind, PtcOutcome, PtcQuota, PtcRequest,
    PtcRunFailure, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker, ToolPtcDispatch,
};
pub use react::{
    pending_request, ReActControl, ReActEngine, ReActObserver, RunDirective, SteeringInstruction,
    ToolControlResolution,
};
pub use session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, HeaderReason,
    InboxTarget, MessageSource, QueuedInput, SessionEventEnvelope, SessionEventPayload, SessionLog,
    SessionPersistencePort, SessionSeq, SessionSurface, SubagentCatalogEntry, SurfaceOp,
    TeamTaskSnapshot, TeamTaskStatus, TokenUsage, ToolCallSpec, ToolErrorInfo, TurnEndReason,
};
pub use spill::{
    spill_find, spill_grep_lines, spill_if_needed, spill_read, spill_read_lines,
    validate_spill_key, SpillLineMatch, SpillLinePage, SpillMatch, SpillPage, SpillSearch,
    SpillStorePort, ToolText,
};
pub use subagent::{
    SubagentActivationSpec, SubagentCapabilities, SubagentCapacity, SubagentMode, SubagentProvider,
    SubagentRecord, SubagentSettledEvent, SubagentStatus, SubagentTree,
};
pub use team_task_board::{TeamTaskBoard, WriteScopeWarning};
pub use tool_pipeline::{
    partition_tool_batch, serialize_core_error, ApprovalPort, PostExecutePolicy, PreExecutePolicy,
    PreToolDecision, SpillPolicyConfig, ToolCardView, ToolExecutionMode, ToolExecutionPipeline,
    ToolExecutionToken, ToolExecutionView, ToolGuard, ToolGuardDenial, ToolPipelineOutcome,
    ToolPresenter, ToolStep,
};
pub use types::{
    A2uiActionAuthority, A2uiAllowedAction, AgentAction, CompletedCall, DecisionAction,
    DecisionContext, DecisionData, DecisionEvidence, DecisionReversibility,
    DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel, DecisionScope, DecisionTarget,
    HitlKind, HitlRequest, HitlResponse, Role, SessionState, SessionStatus, TranscriptEntry,
};
pub use ws_compat::{project_session_event_to_ws_envelopes, project_stream_frame_to_ws_envelope};

pub mod tool_policy;
