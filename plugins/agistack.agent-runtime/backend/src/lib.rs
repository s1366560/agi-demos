//! Native bindings are optional for manifest readers and package verification.
pub use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(any(feature = "in-host", target_arch = "wasm32", test))]
mod policy;
#[cfg(feature = "in-host")]
pub use plugin::{
    collect_lagged_wire_projections, record_recent_wire_session, AgentRuntimeFactory,
    AgentRuntimePlugin, RECENT_WIRE_SESSIONS_CAP,
};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[test]
fn manifest_is_readable_before_host_assembly() {
    let manifest = manifest();
    assert_eq!(manifest.id, AGENT_RUNTIME_PLUGIN_ID);
    assert!(manifest.settings.defaults["preset"].is_string());
}
