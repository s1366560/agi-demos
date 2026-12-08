//! `agistack-harness`: unified agent orchestration harness shared across
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

pub mod composite_tools;
pub mod orchestration;
pub mod preset;
pub mod session_actor;
pub mod supervisor;

pub use composite_tools::{CompositeToolHost, RUN_CODE_TOOL, SPILL_GREP_TOOL, SPILL_READ_TOOL};
pub use orchestration::{
    BackgroundJobInfo, GoalService, JobStatus, JobsService, ManagedSchedule, OrchestrationTools,
    ScheduleService, SessionGoal,
};
pub use preset::{AgentPreset, PresetCatalog, PresetCatalogFile};
pub use session_actor::{HarnessConfig, HarnessEvent, HarnessRuntime};
pub use supervisor::LlmSupervisor;
