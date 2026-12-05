//! The agent orchestration layer: ReAct execution + the append-only Plan DAG +
//! the pluggable runtime harness.
//!
//! This is the Rust realization of the "robust · orchestratable · hot-pluggable"
//! quality axes from `06-agent-core-design.md`: [`react::ReActEngine`] gives
//! crash-recoverable round-boundary execution (ADR-0005); [`plan::Plan`] gives
//! declarative, level-triggered orchestration (ADR-0004); [`harness`] makes the
//! *execution loop itself* pluggable (ADR-0008).

pub mod compaction;
pub mod doom_loop;
pub mod events;
pub mod harness;
pub mod hitl_validation;
pub mod image_offload;
pub mod inbox;
pub mod orchestrator;
pub mod plan;
pub mod react;
pub mod session;
mod session_types;
pub mod spill;
pub mod spill_projection;
pub mod spill_tools;
pub mod team_task_board;
pub mod team_task_commit;
pub mod types;

pub use doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, Health, NextAction, SupervisorPort,
    SupervisorVerdict, TriggerReason,
};
pub use events::{derive_event_id, AgentEventType, EventCategory, EventEnvelope};
pub use harness::{
    EmbeddedHarness, HarnessCtx, HarnessPolicy, HarnessRegistry, OutcomeKind, PreparedAttempt,
    RuntimeHarness, RuntimePlan, SelectionReason, TurnOutcome,
};
pub use orchestrator::{MiniOrchestrator, PlanStore, StepOutcome, StepRunner};
pub use plan::{Plan, PlanStep, StepStatus};
pub use react::{
    pending_request, ReActControl, ReActEngine, ReActObserver, RunDirective, SteeringInstruction,
    ToolControlResolution,
};
pub use types::{
    A2uiActionAuthority, A2uiAllowedAction, AgentAction, CompletedCall, DecisionAction,
    DecisionContext, DecisionData, DecisionEvidence, DecisionReversibility,
    DecisionReversibilityMode, DecisionRisk, DecisionRiskLevel, DecisionScope, DecisionTarget,
    HitlKind, HitlRequest, HitlResponse, Role, SessionState, SessionStatus, TranscriptEntry,
};

pub mod tool_policy;
