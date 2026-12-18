//! Package metadata is available without loading the native service dependencies.
pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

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

#[cfg(any(test, all(target_arch = "wasm32", not(feature = "in-host"))))]
mod protocol;
#[cfg(test)]
mod protocol_tests;
