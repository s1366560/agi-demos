//! agistack.workflows plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
mod plugin_runs;
#[cfg(feature = "in-host")]
pub use plugin::*;

#[cfg(feature = "in-host")]
mod service;
#[cfg(feature = "in-host")]
pub use agistack_workflows_contracts::{
    WorkflowDefinition, WorkflowExecutorPort, WorkflowRunResult, WorkflowStep, WorkflowStepOutcome,
    WorkflowStore,
};
#[cfg(feature = "in-host")]
pub use service::WorkflowService;

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[cfg(any(test, all(target_arch = "wasm32", not(feature = "in-host"))))]
mod policy;
