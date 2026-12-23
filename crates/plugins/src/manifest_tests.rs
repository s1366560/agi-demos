use super::*;

#[test]
fn incomplete_v2_manifests_cannot_fall_back_to_a_legacy_runtime() {
    for version in ["2.0", "2.1", "2.2"] {
        assert!(parse_manifest_value(json!({
            "schema_version": version, "id": "demo", "name": "Demo", "version": "1.0.0"
        }))
        .is_err());
    }
}

#[test]
fn loads_dsh_v1_package_json_and_lifts_to_schema_v2() {
    let dir = std::env::temp_dir().join(format!("agistack-dsh-lift-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("skills/hello")).unwrap();
    std::fs::write(
        dir.join("package.json"),
        r#"{
          "name": "@demo/dsh-pack",
          "version": "1.2.3",
          "description": "DSH compatible bundle",
          "engines": { "dsh": "^0.2.0" },
          "dsh": { "manifestVersion": 1, "bundle": { "platforms": ["linux", "macos"] } }
        }"#,
    )
    .unwrap();

    let manifest = load_package_manifest(&dir).unwrap();
    assert_eq!(manifest.schema_version, "2.0");
    assert_eq!(manifest.id, "demo-dsh-pack");
    assert_eq!(manifest.assets.skills_dir.as_deref(), Some("skills"));
    assert!(manifest
        .permissions
        .required
        .contains(&"event:request:skills.*".to_string()));
    assert!(verify_package_entries(&dir, &manifest).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_package_asset_blocks_manifest_and_backend_entry_unless_declared_ui() {
    let dir = std::env::temp_dir().join(format!("agistack-asset-guard-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("ui")).unwrap();
    std::fs::write(dir.join("index.js"), "export function activate() {}").unwrap();
    std::fs::write(dir.join("ui/panel.mjs"), "export default () => null;").unwrap();
    std::fs::write(
        dir.join(PLUGIN_MANIFEST_FILENAME),
        r#"{
          "schema_version": "2.0",
          "id": "demo.asset.guard",
          "name": "Asset Guard",
          "version": "1.0.0",
          "runtime": { "kind": "wasm_js", "entry": "index.js" },
          "ui": {
            "views": [{
              "id": "panel",
              "title": "Panel",
              "renderer": "client_module",
              "entry": "ui/panel.mjs"
            }]
          }
        }"#,
    )
    .unwrap();

    assert!(read_package_asset(&dir, "agistack-plugin.json").is_err());
    assert!(read_package_asset(&dir, "./agistack-plugin.json").is_err());
    assert!(read_package_asset(&dir, "index.js").is_err());
    assert!(read_package_asset(&dir, "./index.js").is_err());
    let (mime, bytes) = read_package_asset(&dir, "ui/panel.mjs").unwrap();
    assert_eq!(mime, "application/javascript; charset=utf-8");
    assert!(String::from_utf8_lossy(&bytes).contains("export default"));

    // If a plugin explicitly declares the same file as a UI view entry, allow serving it.
    let dir2 = std::env::temp_dir().join(format!("agistack-asset-shared-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir2).unwrap();
    std::fs::write(dir2.join("shared.mjs"), "export default () => null;").unwrap();
    std::fs::write(
        dir2.join(PLUGIN_MANIFEST_FILENAME),
        r#"{
          "schema_version": "2.0",
          "id": "demo.asset.shared",
          "name": "Shared Entry",
          "version": "1.0.0",
          "runtime": { "kind": "wasm_js", "entry": "shared.mjs" },
          "ui": {
            "views": [{
              "id": "panel",
              "title": "Panel",
              "renderer": "client_module",
              "entry": "shared.mjs"
            }]
          }
        }"#,
    )
    .unwrap();
    assert!(read_package_asset(&dir2, "shared.mjs").is_ok());
    assert!(read_package_asset(&dir2, "agistack-plugin.json").is_err());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}
