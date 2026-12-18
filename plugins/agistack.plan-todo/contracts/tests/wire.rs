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

#[test]
fn plan_documents_and_approval_receipts_support_rolling_updates() {
    use agistack_plan_todo_contracts::{ApprovePlanResponse, PlanDocumentDto};
    let mut plan = json!({"session_id":"a","version":7,"title":"test","content_markdown":"steps","status":"approved","updated_at_ms":123});
    let original: PlanDocumentDto = serde_json::from_value(plan.clone()).unwrap();
    assert!(original.receipt.is_none());
    assert_eq!(serde_json::to_value(original).unwrap(), plan);
    let receipt = json!({"operation_id":"abc","approve":true,"status":"pending","retryable":true});
    plan["receipt"] = receipt.clone();
    let data = json!({"plan":plan,"receipt":receipt});
    let response: ApprovePlanResponse = serde_json::from_value(data.clone()).unwrap();
    assert_eq!(serde_json::to_value(response).unwrap(), data);
}
