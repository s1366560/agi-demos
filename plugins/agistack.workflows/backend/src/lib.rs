//! agistack.workflows plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

mod service;
pub use agistack_workflows_contracts::{
    WorkflowDefinition, WorkflowExecutorPort, WorkflowRunResult, WorkflowStep, WorkflowStepOutcome,
    WorkflowStore,
};
pub use service::WorkflowService;
