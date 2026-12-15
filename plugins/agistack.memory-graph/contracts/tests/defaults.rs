use serde_json::{from_value, json};

#[test]
fn legacy_defaults_stay_wire_compatible() {
    let memory: agistack_memory_graph_contracts::CreateMemoryRequest =
        from_value(json!({"title":"note","content":"test"})).unwrap();
    assert!(memory.project_id.is_empty() && memory.tags.is_empty());
}
