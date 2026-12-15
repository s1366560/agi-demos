//! `agistack-core`: the runtime-agnostic portable domain core of AGI Stack.
//!
//! Portability invariants:
//!   - zero tokio, zero runtime-specific APIs;
//!   - zero `std::time` (time is injected via [`ports::Clock`]);
//!   - zero task spawning inside the core;
//!   - compiles unchanged to native servers, desktop, `wasm32-unknown-unknown`, and mobile.

pub mod agent;
pub mod community;
pub mod fs_port;
pub mod graph;
pub mod knowledge;
pub mod model;
pub mod ports;
pub mod ports_container;
pub mod project_schema;
pub mod service;
pub mod subprocess_port;
pub mod sync;
pub mod tool_control;
pub mod tool_definition;
pub mod tool_permission;
pub mod util;

pub use agent::{
    claim_session_step_batch, drain_agent_inbox_to_session, enqueue_session_input,
    fold_session_inbox, is_context_overflow_error, record_ptc_dispatches,
    recover_orphaned_tool_calls, select_balanced_compaction_span, spill_find, spill_grep_lines,
    spill_read, spill_read_lines, AgentAction, AgentLoopDriver, AnchoredTokenMeter, ApprovalPort,
    AroundExecuteMiddleware, AssistantStreamFrame, BuiltinProjectionCheckpoint, CacheControlHint,
    CancelRegistration, CharEstimateTokenMeter, ChildTurnRequest, CompactStreamFrame,
    CompactionLoopHook, CompactionPolicy, CompactionSeam, CompactionSeamReport, ContentBlock,
    CostBudget, CostTracker, DecisionAction, DecisionContext, DecisionData, DecisionEvidence,
    DecisionReversibility, DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel,
    DecisionScope, DecisionTarget, DerivedModelMessage, DerivedRole, DoomLoopDetector, EpochHeader,
    ExtractiveCompactionSummarizer, HeaderReason, Health, HitlKind, HitlRequest, HitlResponse,
    InboxTarget, LiveCompactionPolicyFn, LoopCancellation, LoopHookPort, LoopTurnResult,
    MessageSource, ModelStepOutput, ModelStepRequest, NextAction, NoopLoopHook, Plan, PlanStep,
    PostExecutePolicy, PreExecutePolicy, PreStepAdmission, PreToolDecision,
    PrefixReusingLlmSummarizer, ProjectionCheckpoint, ProjectionCheckpointRow, ProjectionUnit,
    PtcDispatchProjection, PtcFailureKind, PtcOutcome, PtcQuota, PtcRequest, PtcRunFailure,
    PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker, QueuedInput, RequestContext,
    ResolvedModelRoute, Role, SessionEventEnvelope, SessionEventPayload, SessionHeader,
    SessionInboxSnapshot, SessionLeasePort, SessionLeaseToken, SessionLog, SessionPersistencePort,
    SessionProjectionRegistry, SessionProjectionsSnapshot, SessionSeq, SessionState, SessionStatus,
    SessionSurface, SpillLineMatch, SpillLinePage, SpillMatch, SpillPage, SpillPolicyConfig,
    SpillSearch, SpillStorePort, Stage1Report, StaticToolStepProvider, StepErrorRecovery,
    StepStatus, StopReason, SubagentActivationSpec, SubagentCapabilities, SubagentCapacity,
    SubagentCatalogEntry, SubagentMode, SubagentProvider, SubagentRecord, SubagentRecordSummary,
    SubagentSettleRequest, SubagentSettledEvent, SubagentStatus, SubagentTree, SupervisorPort,
    SupervisorVerdict, SurfaceModelPort, SurfaceOp, SyncedSessionJournal, TeamTaskBoard,
    TeamTaskSnapshot, TeamTaskStatus, TokenMeterPort, TokenUsage, ToolCallContext, ToolCallSpec,
    ToolCardProjection, ToolCardStatus, ToolCardView, ToolErrorInfo, ToolExecuteNext,
    ToolExecutionMode, ToolExecutionPipeline, ToolExecutionToken, ToolExecutionView, ToolGuard,
    ToolGuardDenial, ToolPipelineOutcome, ToolPresenter, ToolPtcDispatch, ToolRiskMetadata,
    ToolStep, ToolStepProvider, ToolText, TranscriptEntry, TriggerReason, TurnEndReason,
    TurnRunOptions, WriteScopeWarning, BUILTIN_PROJECTION_STATE_VERSION,
    DEFAULT_MAX_PARALLEL_TOOL_CALLS, PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};
pub use community::{
    detect_communities, modularity, Community, CommunityEdge, DEFAULT_MIN_COMMUNITY_SIZE,
};
pub use fs_port::{
    compute_fs_version_from_bytes, format_dir_fs_version, FileSystemPort, FsDirEntry,
    FsEditOutcome, FsEditRequest, FsEntryKind, FsError, FsGrepHit, FsInfo, FsObservation,
    FsPatchOutcome, FsResult, FsTarget, FsVersion, FsVersionHasher, FsWriteIntent, FsWriteOutcome,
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
    ObjectStore, PortBinding, ProjectionCheckpointPort, RelationshipDraft, RerankHit, RerankPort,
    ScoredId, StreamEntry, ToolHost, VectorIndexPort,
};
pub use service::MemoryService;
pub use subprocess_port::{
    hardened_git_args, SandboxDenialClass, SandboxMode, SubprocessOutput, SubprocessPort,
    SubprocessRequest, HARDENED_GIT_ARGS,
};
pub use sync::{reconcile, Replica, SyncRecord, VersionVector};
