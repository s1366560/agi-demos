use serde_json::{from_value, json};

#[test]
fn legacy_defaults_stay_wire_compatible() {
    let run: agistack_workflows_contracts::RunWorkflowRequest = from_value(json!({})).unwrap();
    assert_eq!(run.session_id, None);
}

#[test]
fn structured_input_is_accepted_but_a_client_cannot_supply_the_program() {
    use agistack_workflows_contracts::RunWorkflowRequest;
    let body = json!({"session_id":"s","input":{"branch":"feature","limit":42}});
    let run: RunWorkflowRequest = from_value(body.clone()).unwrap();
    assert_eq!(serde_json::to_value(run).unwrap()["input"], body["input"]);
    assert!(from_value::<RunWorkflowRequest>(json!({"input":"foreign"})).is_err());
    assert!(from_value::<RunWorkflowRequest>(json!({"artifact":"other"})).is_err());
}
