//! Zero-privilege `agistack.cloud-sandbox` plugin.

pub const CLOUD_SANDBOX_PLUGIN_ID: &str = "agistack.cloud-sandbox";

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod config;
#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
mod routes;

#[cfg(feature = "in-host")]
pub use plugin::{CloudSandboxFactory, CloudSandboxPlugin};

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
