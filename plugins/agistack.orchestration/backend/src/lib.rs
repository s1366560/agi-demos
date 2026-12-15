//! agistack.orchestration plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

#[cfg(feature = "in-host")]
mod schedules;

mod service;
pub use agistack_orchestration_contracts::{
    GoalStore, ManagedSchedule, SchedulePersistencePort, SessionGoal,
};
pub use service::{
    BackgroundJobInfo, GoalService, JobStatus, JobsService, OrchestrationTools, ScheduleService,
};
