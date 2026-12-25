use agistack_plugin_abi::{DispatchMode, PluginManifestV2, PluginRuntimeKind, ScopePath};
use agistack_runtime::ScopedLayers;

#[test]
fn runtime_uses_the_portable_schema_without_changing_v2_wire_names() {
    let manifest = PluginManifestV2::new("sample", "Sample", "1.0.0", PluginRuntimeKind::WasmJs);
    let wire = serde_json::to_value(&manifest).unwrap();
    assert_eq!(wire["schema_version"], "2.0");
    assert_eq!(wire["runtime"]["kind"], "wasm_js");
    let legacy: agistack_runtime::manifest::PluginManifestV2 =
        serde_json::from_value(wire).unwrap();
    assert_eq!(legacy, manifest);
    assert_eq!(
        serde_json::to_string(&DispatchMode::Waterfall).unwrap(),
        "\"waterfall\""
    );
}

#[test]
fn scope_paths_are_structured_and_agent_overrides_fall_back_within_the_session() {
    let agent = ScopePath::Session {
        tenant_id: "a".into(),
        workspace_id: "root".into(),
        session_id: "chat".into(),
        agent_id: Some("assistant".into()),
    };
    let mut layers = ScopedLayers::<Vec<i32>>::default();
    for (i, level) in agent.ancestors().iter().rev().enumerate() {
        layers.get_or_default(level).push(i as i32);
    }
    let path = agent.ancestors();
    assert_eq!(path.len(), 5);
    assert_eq!(path[0], agent);
    assert!(matches!(path[1], ScopePath::Session { agent_id: None, .. }));
    assert!(matches!(path[2], ScopePath::Workspace { .. }));
    assert_eq!(path[3], ScopePath::for_tenant("a"));
    assert_eq!(path[4], ScopePath::Global);
    assert!(layers.get(&ScopePath::for_tenant("b")).is_none());
    assert_eq!(layers.remove(&agent), Some(vec![4]));
    assert_eq!(layers.get(&path[1]), Some(&vec![3]));
    assert!(ScopePath::for_tenant("").validate().is_err());
    assert!(ScopePath::Tenant {
        tenant_id: "*".into()
    }
    .validate()
    .is_err());
}

#[test]
fn v21_dispatch_is_explicit_and_v20_keeps_legacy_delivery() {
    let mut raw = serde_json::json!({
        "schema_version": "2.1", "id": "probe", "name": "Probe", "version":"1.0.0",
        "runtime": {"kind": "native_module"},
        "events": {"publishes": [{"topic":"changed"},{"topic":"lookup","mode":"bail"}],
                   "intercepts":[{"topic":"audit"},{"topic":"filter","short_circuit":true}]}
    });
    let manifest: PluginManifestV2 = serde_json::from_value(raw.clone()).unwrap();
    manifest.validate().unwrap();
    assert_eq!(manifest.publish_mode("changed"), Some(DispatchMode::Emit));
    assert_eq!(manifest.publish_mode("lookup"), Some(DispatchMode::Bail));
    assert!(!manifest.events.intercepts[0].short_circuit);
    assert!(manifest.events.intercepts[1].short_circuit);
    raw["schema_version"] = "2.0".into();
    let old: PluginManifestV2 = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(old.publish_mode("changed"), None);
    assert_eq!(old.publish_mode("lookup"), None);
    raw["schema_version"] = "3.0".into();
    assert!(serde_json::from_value::<PluginManifestV2>(raw)
        .unwrap()
        .validate()
        .is_err());
}
