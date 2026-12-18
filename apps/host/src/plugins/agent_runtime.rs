//! Inject the host's workspace adapter into the packaged agent backend.
use super::workspace_sync::WorkspaceAdapter;
#[cfg(test)]
pub use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_harness::HarnessRuntime;
use agistack_runtime::{PluginFactory, PluginManifestV2, ZeroPrivilegePlugin};
use std::sync::Arc;

pub struct AgentRuntimeFactory(agistack_agent_runtime::AgentRuntimeFactory);
impl AgentRuntimeFactory {
    pub fn new(harness: Arc<HarnessRuntime>, initial_permission_preset: String) -> Self {
        Self(agistack_agent_runtime::AgentRuntimeFactory::new(
            harness,
            initial_permission_preset,
            Arc::new(WorkspaceAdapter),
        ))
    }
}

impl PluginFactory for AgentRuntimeFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        self.0.guest_contract()
    }
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        self.0.legacy_guest_contract(profile, base_version)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}

#[cfg(test)]
pub(super) fn test_agent(
    harness: Arc<HarnessRuntime>,
    preset: String,
) -> agistack_agent_runtime::AgentRuntimePlugin {
    agistack_agent_runtime::AgentRuntimePlugin::new(harness, preset, Arc::new(WorkspaceAdapter))
}
#[cfg(test)]
pub(super) use agistack_agent_runtime::{
    collect_lagged_wire_projections, record_recent_wire_session, RECENT_WIRE_SESSIONS_CAP,
};
#[cfg(test)]
mod bot_tests;
#[cfg(test)]
#[path = "subagent_event_fencing_tests.rs"]
mod subagent_event_fencing_tests;
