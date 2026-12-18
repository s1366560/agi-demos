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
#[cfg(feature = "in-host")]
pub use schedules::ledger::ScheduleLedger;

#[cfg(feature = "in-host")]
mod service;
#[cfg(feature = "in-host")]
pub use agistack_orchestration_contracts::{
    GoalStore, ManagedSchedule, SchedulePersistencePort, SessionGoal,
};
#[cfg(feature = "in-host")]
pub use service::{
    BackgroundJobInfo, GoalService, JobStatus, JobsService, OrchestrationTools, ScheduleService,
};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;
mod policy;
