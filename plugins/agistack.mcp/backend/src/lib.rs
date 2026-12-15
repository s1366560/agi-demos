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

mod execd_transport;
pub use execd_transport::{
    build_execd_mcp_config, resolve_local_execd_binary, ExecdMountSpec, ExecdTransportMode,
};
