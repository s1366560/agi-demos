//! agistack.subagent-team plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
mod team_tasks;
#[cfg(feature = "in-host")]
pub use plugin::*;
