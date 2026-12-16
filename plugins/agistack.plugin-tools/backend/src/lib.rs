//! Self-referential Agent-First plugin & runtime inspection tools compiled to
//! `wasm32-unknown-unknown` (`wasm_module`) or `in-host`.
mod plugin;
pub use plugin::*;

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    PluginToolsPlugin::build_manifest()
}

#[test]
fn manifest_matches_package_directory() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        dir.parent().unwrap().file_name().unwrap(),
        manifest().id.as_str()
    );
}
