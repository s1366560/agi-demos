//! Event-sourced agent orchestration primitives for AGI Stack.

pub mod compaction;
pub mod compaction_seam;
pub mod doom_loop;
pub mod hitl_validation;
pub mod image_offload;
pub mod inbox;
pub mod loop_driver;
pub mod plan;
pub mod projections;
pub mod ptc;
pub mod session;
pub mod session_lease;
mod session_types;
pub mod spill;
pub mod spill_projection;
pub mod spill_tools;
pub mod subagent;
mod subagent_types;
pub mod team_task_board;
pub mod team_task_commit;
pub mod tool_pipeline;
pub mod types;

pub use compaction_seam::{
    is_context_overflow_error, select_balanced_compaction_span, AnchoredTokenMeter,
    CharEstimateTokenMeter, CompactionLoopHook, CompactionPolicy, CompactionSeam,
    CompactionSeamReport, ExtractiveCompactionSummarizer, LiveCompactionPolicyFn,
    PrefixReusingLlmSummarizer, Stage1Report, SyncedSessionJournal, TokenMeterPort,
};
pub use doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, Health, NextAction, SupervisorPort,
    SupervisorVerdict, TriggerReason,
};
pub use loop_driver::{
    drain_agent_inbox_to_session, recover_orphaned_tool_calls, AgentLoopDriver, CancelRegistration,
    LoopCancellation, LoopHookPort, LoopTurnResult, ModelStepOutput, ModelStepRequest,
    NoopLoopHook, PreStepAdmission, ResolvedModelRoute, StaticToolStepProvider, StepErrorRecovery,
    SurfaceModelPort, ToolStepProvider, TurnRunOptions, DEFAULT_MAX_PARALLEL_TOOL_CALLS,
};
pub use plan::{Plan, PlanStep, StepStatus};
pub use projections::{
    claim_session_step_batch, enqueue_session_input, fold_session_inbox, AssistantStreamFrame,
    BuiltinProjectionCheckpoint, ProjectionCheckpoint, ProjectionCheckpointRow, ProjectionUnit,
    PtcDispatchProjection, SessionInboxSnapshot, SessionProjectionRegistry,
    SessionProjectionsSnapshot, ToolCardProjection, ToolCardStatus,
    BUILTIN_PROJECTION_STATE_VERSION, PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};
pub use ptc::{
    cap_ptc_output, record_ptc_dispatches, PtcFailureKind, PtcOutcome, PtcQuota, PtcRequest,
    PtcRunFailure, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker, ToolPtcDispatch,
};
pub use session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole,
    EpochHeader, HeaderReason, InboxTarget, MessageSource, QueuedInput, RequestContext,
    SessionEventEnvelope, SessionEventPayload, SessionHeader, SessionLog, SessionPersistencePort,
    SessionSeq, SessionSurface, StopReason, SubagentCatalogEntry, SurfaceOp, TeamTaskSnapshot,
    TeamTaskStatus, TokenUsage, ToolCallSpec, ToolErrorInfo, TurnEndReason,
};
pub use session_lease::{SessionLeasePort, SessionLeaseToken};
pub use spill::{
    spill_find, spill_grep_lines, spill_if_needed, spill_read, spill_read_lines,
    validate_spill_key, SpillLineMatch, SpillLinePage, SpillMatch, SpillPage, SpillSearch,
    SpillStorePort, ToolText,
};
pub use subagent::{
    ChildTurnRequest, SubagentActivationSpec, SubagentCapabilities, SubagentCapacity, SubagentMode,
    SubagentProvider, SubagentRecord, SubagentRecordSummary, SubagentSettleRequest,
    SubagentSettledEvent, SubagentStatus, SubagentTree,
};
pub use team_task_board::{TeamTaskBoard, WriteScopeWarning};
pub use tool_pipeline::{
    partition_tool_batch, serialize_core_error, ApprovalPort, AroundExecuteMiddleware,
    PostExecutePolicy, PreExecutePolicy, PreToolDecision, SpillPolicyConfig, ToolCallContext,
    ToolCardView, ToolExecuteNext, ToolExecutionMode, ToolExecutionPipeline, ToolExecutionToken,
    ToolExecutionView, ToolGuard, ToolGuardDenial, ToolPipelineOutcome, ToolPresenter,
    ToolRiskMetadata, ToolStep,
};
pub use types::{
    A2uiActionAuthority, A2uiAllowedAction, AgentAction, CompletedCall, DecisionAction,
    DecisionContext, DecisionData, DecisionEvidence, DecisionReversibility,
    DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel, DecisionScope, DecisionTarget,
    HitlKind, HitlRequest, HitlResponse, Role, SessionState, SessionStatus, TranscriptEntry,
};
