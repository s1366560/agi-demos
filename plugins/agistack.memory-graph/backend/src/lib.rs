//! agistack.memory-graph plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

#[cfg(feature = "in-host")]
use agistack_memory_graph_contracts::storage;
#[cfg(feature = "in-host")]
mod tools;
#[cfg(feature = "in-host")]
pub use storage::{StaticTenantMemoryResolver, TenantMemoryResolver};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[cfg(all(test, feature = "in-host"))]
mod index_tests;

#[cfg(feature = "in-host")]
mod adapter;
#[cfg(any(feature = "in-host", target_arch = "wasm32", test))]
mod policy;
