//! agistack.subagent-team plugin compiled to `wasm32-unknown-unknown` (`wasm_module`) or `in-host`.
mod plugin;
mod team_tasks;
pub use plugin::*;

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    SubagentTeamPlugin::build_manifest()
}
