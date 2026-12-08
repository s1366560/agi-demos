//! `agistack-core`: the runtime-agnostic portable core of agi-stack.
//!
//! It is the production realization of the architecture in
//! `agi-stack/docs/architecture/` — distilled from the decision spike in
//! `spikes/rust-portable-core/`. It carries the domain model, the hexagonal
//! ports, the `MemoryService`, and the agent orchestration (ReAct + Plan DAG).
//!
//! Portability discipline (`01-portable-core.md` §1, ADR-0001):
//!   - no tokio, no runtime-specific APIs;
//!   - no `std::time` (time is injected via [`ports::Clock`]);
//!   - no task spawning inside the core;
//!   - every side effect is a port in [`ports`].
//!
//! These rules are what let the same crate compile unchanged to native servers,
//! `wasm32-unknown-unknown`, iOS and Android.

pub mod agent;
pub mod automation_permission;
pub mod community;
pub mod graph;
pub mod knowledge;
pub mod model;
pub mod ports;
pub mod project_schema;
pub mod service;
pub mod sync;
pub mod tool_definition;
pub mod util;

pub use agent::{
    claim_session_step_batch, derive_event_id, drain_agent_inbox_to_session, enqueue_session_input,
    fold_session_inbox, is_context_overflow_error, pending_request,
    project_session_event_to_ws_envelopes, project_stream_frame_to_ws_envelope,
    record_ptc_dispatches, select_balanced_compaction_span, spill_find, spill_grep_lines,
    spill_read, spill_read_lines, AgentAction, AgentEventType, AgentLoopDriver, ApprovalPort,
    AssistantStreamFrame, CharEstimateTokenMeter, CompactStreamFrame, CompactionLoopHook,
    CompactionPolicy, CompactionSeam, CompactionSeamReport, ContentBlock, CostBudget, CostTracker,
    DecisionAction, DecisionContext, DecisionData, DecisionEvidence, DecisionReversibility,
    DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel, DecisionScope, DecisionTarget,
    DerivedModelMessage, DerivedRole, DoomLoopDetector, EmbeddedHarness, EpochHeader,
    EventCategory, EventEnvelope, ExtractiveCompactionSummarizer, HarnessCtx, HarnessPolicy,
    HarnessRegistry, HeaderReason, Health, HitlKind, HitlRequest, HitlResponse, InboxTarget,
    LoopCancellation, LoopHookPort, LoopTurnResult, MessageSource, MiniOrchestrator,
    ModelStepOutput, NextAction, NoopLoopHook, OutcomeKind, Plan, PlanStep, PlanStore,
    PostExecutePolicy, PreExecutePolicy, PreStepAdmission, PreToolDecision, PreparedAttempt,
    ProjectionCheckpoint, ProjectionCheckpointRow, ProjectionUnit, PtcDispatchProjection,
    PtcFailureKind, PtcOutcome, PtcQuota, PtcRequest, PtcRunFailure, PtcRuntimePort,
    PtcToolCallRecord, PtcToolInvoker, QueuedInput, ReActControl, ReActEngine, Role, RunDirective,
    RuntimeHarness, RuntimePlan, SelectionReason, SessionEventEnvelope, SessionEventPayload,
    SessionInboxSnapshot, SessionLog, SessionPersistencePort, SessionProjectionRegistry,
    SessionProjectionsSnapshot, SessionSeq, SessionState, SessionStatus, SessionSurface,
    SpillLineMatch, SpillLinePage, SpillMatch, SpillPage, SpillPolicyConfig, SpillSearch,
    SpillStorePort, Stage1Report, SteeringInstruction, StepErrorRecovery, StepOutcome, StepRunner,
    StepStatus, SubagentActivationSpec, SubagentCapabilities, SubagentCapacity,
    SubagentCatalogEntry, SubagentMode, SubagentProvider, SubagentRecord, SubagentSettledEvent,
    SubagentStatus, SubagentTree, SupervisorPort, SupervisorVerdict, SurfaceModelPort, SurfaceOp,
    SyncedSessionJournal, TeamTaskBoard, TeamTaskSnapshot, TeamTaskStatus, TokenMeterPort,
    TokenUsage, ToolCallSpec, ToolCardProjection, ToolCardStatus, ToolCardView, ToolErrorInfo,
    ToolExecutionMode, ToolExecutionPipeline, ToolExecutionToken, ToolExecutionView, ToolGuard,
    ToolGuardDenial, ToolPipelineOutcome, ToolPresenter, ToolPtcDispatch, ToolStep, ToolText,
    TranscriptEntry, TriggerReason, TurnEndReason, TurnOutcome, WriteScopeWarning,
};
pub use community::{
    detect_communities, modularity, Community, CommunityEdge, DEFAULT_MIN_COMMUNITY_SIZE,
};
pub use graph::{
    hybrid_rank, jaccard, mmr_rerank, rrf_fuse, time_decay, tokenize, Candidate, RankedId,
    HALF_LIFE_DAYS, KEYWORD_WEIGHT, MMR_LAMBDA, MS_PER_DAY, RRF_K, VECTOR_WEIGHT,
};
pub use model::{
    Entity, Episode, GraphEntity, Memory, Project, Relationship, SourceType, Subgraph,
};
pub use ports::{
    ChangeEvent, ChangeLog, CheckpointStore, Clock, ContainerRuntime, ContainerSpec,
    ContainerState, ContainerStatus, CoreError, CoreResult, EmailMessage, EmailSender,
    EmbeddingPort, EventStream, GraphStore, LlmPort, MemoryDraft, MemoryRepository, ObjectMeta,
    ObjectStore, PortBinding, RelationshipDraft, RerankHit, RerankPort, ScoredId, StreamEntry,
    ToolHost, VectorIndexPort,
};
pub use service::MemoryService;
pub use sync::{reconcile, Replica, SyncRecord, VersionVector};

pub mod model_request;

pub mod tool_control;
pub mod tool_permission;
