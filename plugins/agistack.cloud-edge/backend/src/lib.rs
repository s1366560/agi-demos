//! Zero-privilege `agistack.cloud-edge` plugin.
//!
//! Delivers end-cloud fusion:
//! 1. Client Local vs. Cloud/Device execution target routing (`agent.execution.*` bail hooks)
//! 2. Cloud-to-Client task dispatch over authenticated reverse WebSocket tunnel + Agent-First tools
//! 3. Tenant- and user-scoped logged-in device registry with live presence

pub const CLOUD_EDGE_PLUGIN_ID: &str = "agistack.cloud-edge";

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod binding_store;
#[cfg(feature = "in-host")]
mod cloud_client;
#[cfg(feature = "in-host")]
mod cloud_ws_bridge;
#[cfg(feature = "in-host")]
mod device_registry;
#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
mod relay;
#[cfg(feature = "in-host")]
mod routes;
#[cfg(feature = "in-host")]
mod task_dispatcher;
#[cfg(feature = "in-host")]
mod tunnel_client;
#[cfg(feature = "in-host")]
mod tunnel_server;

#[cfg(feature = "in-host")]
pub use plugin::{CloudEdgeFactory, CloudEdgePlugin};
#[cfg(feature = "in-host")]
pub use relay::{DeviceTunnelRelayPort, RelayedTunnelFrame};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[test]
fn manifest_matches_package_directory() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        dir.parent().unwrap().file_name().unwrap(),
        manifest().id.as_str()
    );
}
