use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionMode, PersistedPlanState, TOPIC_PLAN_MODE_SET,
};
use serde_json::json;

#[test]
fn approval_default_and_persisted_mode_remain_compatible() {
    let request: ApprovePlanRequest = serde_json::from_value(json!({})).unwrap();
    assert!(request.approve);
    assert_eq!(TOPIC_PLAN_MODE_SET, "plan.mode.set");
    let mode: PersistedPlanState = serde_json::from_value(json!({
        "session_id":"sample", "mode":"plan", "plan":null, "updated_at_ms": 123
    }))
    .unwrap();
    assert_eq!(mode.mode, ExecutionMode::Plan);
}
