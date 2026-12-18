//! agistack.mcp plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

#[cfg(feature = "in-host")]
mod bot;

#[cfg(feature = "in-host")]
mod execd_transport;
#[cfg(feature = "in-host")]
pub use execd_transport::{
    build_execd_mcp_config, resolve_local_execd_binary, ExecdMountSpec, ExecdTransportMode,
};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[cfg(any(test, all(target_arch = "wasm32", not(feature = "in-host"))))]
mod policy;
