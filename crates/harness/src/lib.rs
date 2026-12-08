//! `agistack-harness`: unified agent orchestration harness shared across
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

pub mod composite_tools;
pub mod guards;
pub mod orchestration;
pub mod preset;
pub mod profile;
pub(crate) mod runtime_types;
pub mod session_actor;
pub mod subagent_tools;
pub mod supervisor;

pub use composite_tools::{CompositeToolHost, RUN_CODE_TOOL, SPILL_GREP_TOOL, SPILL_READ_TOOL};
pub use guards::{
    ApprovalDecision, ApprovalLedger, PendingApproval, PermissionPreset, PermissionPresetPolicy,
    RepeatToolReminderPolicy, TimeoutAroundMiddleware, ASK_USER_TOOL,
};
pub use orchestration::{
    BackgroundJobInfo, GoalService, JobStatus, JobsService, ManagedSchedule, OrchestrationTools,
    SchedulePersistencePort, ScheduleService, SessionGoal,
};
pub use preset::{AgentPreset, PresetCatalog, PresetCatalogFile};
pub use profile::RuntimeProfileConfig;
pub use session_actor::{HarnessConfig, HarnessEvent, HarnessRuntime};
pub use subagent_tools::{
    CoordinationTools, SubagentRunnerPort, SubagentSpawnOutcome, SPAWN_SUBAGENT_TOOL,
    TEAM_TASK_CREATE_TOOL, TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL,
};
pub use supervisor::LlmSupervisor;
