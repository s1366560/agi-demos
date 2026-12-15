use serde_json::{from_value, json};

#[test]
fn legacy_defaults_stay_wire_compatible() {
    let run: agistack_workflows_contracts::RunWorkflowRequest = from_value(json!({})).unwrap();
    assert_eq!(run.session_id, None);
}
