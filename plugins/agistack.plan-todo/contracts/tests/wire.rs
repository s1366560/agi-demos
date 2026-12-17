use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionMode, PersistedPlanState, TOPIC_PLAN_MODE_SET,
};
use serde_json::json;

#[test]
fn approval_requires_decision_and_version_while_persisted_mode_remains_compatible() {
    for body in [
        json!({}),
        json!({"approve": true}),
        json!({"version":1}),
        json!({"version":1,"approve":"yes"}),
        json!({"version":1,"approve":true,"approved":false}),
    ] {
        assert!(serde_json::from_value::<ApprovePlanRequest>(body).is_err());
    }
    let request: ApprovePlanRequest =
        serde_json::from_value(json!({"approve":false,"version":1})).unwrap();
    assert!(!request.approve);
    assert_eq!(TOPIC_PLAN_MODE_SET, "plan.mode.set");
    let mode: PersistedPlanState = serde_json::from_value(json!({
        "session_id":"sample", "mode":"plan", "plan":null, "updated_at_ms": 123
    }))
    .unwrap();
    assert_eq!(mode.mode, ExecutionMode::Plan);
}
