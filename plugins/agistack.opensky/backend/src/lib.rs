//! `agistack.opensky` plugin compiled to `wasm32-unknown-unknown` (`wasm_module`) or `in-host`.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

pub mod policy;

#[cfg(feature = "in-host")]
mod agent_turn;
#[cfg(feature = "in-host")]
mod browser;
#[cfg(feature = "in-host")]
mod commands;
#[cfg(feature = "in-host")]
pub mod guard;
#[cfg(feature = "in-host")]
mod learning;
#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
mod recordings;
#[cfg(feature = "in-host")]
mod routes;
#[cfg(feature = "in-host")]
mod voice;
#[cfg(feature = "in-host")]
mod voice_loop;
#[cfg(feature = "in-host")]
mod workflows;

#[cfg(feature = "in-host")]
pub use plugin::{OpenskyFactory, OpenskyImageStore, OpenskyPlugin, OpenskyState, PLUGIN_ID};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;
