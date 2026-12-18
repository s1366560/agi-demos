use super::*;

#[test]
fn session_list_resolves_hidden_presets_without_changing_stored_headers() {
    let presets = PresetCatalog::from_yaml_str(
        r#"
schema_version: 1
presets:
  - { id: builtin:planner, name: planner, display_name: Planner, enabled: true, discoverable: false }
  - { id: disabled, name: disabled, display_name: Disabled, enabled: false }
"#,
    )
    .unwrap();
    assert_eq!(presets.discoverable().count(), 0);
    for (recorded, available) in [
        (Some("builtin:planner"), Some(true)),
        (Some("planner"), Some(true)),
        (Some("disabled"), Some(false)),
        (Some("missing"), Some(false)),
        (None, None),
    ] {
        let header: SessionHeader = serde_json::from_value(json!({
            "session_id":"s", "tenant_id":"tenant", "format_version":3, "agent_preset":recorded,
            "created_at_ms":1, "updated_at_ms":2, "inherited_event_count":4
        }))
        .unwrap();
        let mut expected = json!(header);
        if let Some(value) = available {
            expected["agent_preset_available"] = json!(value);
        }
        assert_eq!(json!(session_summary(header, &presets)), expected);
    }
}
