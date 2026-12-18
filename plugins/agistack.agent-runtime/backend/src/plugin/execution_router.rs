//! Shared execution-router bail helpers for `agistack.agent-runtime` HTTP and EventBus entrypoints.

use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

pub(super) async fn bail_dispatch(
    scoped: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: &str,
    tenant_id: &str,
    message: &str,
    preset_id: Option<&str>,
    attachment_ids: &[String],
) -> RuntimeResult<Option<Value>> {
    scoped
        .events_bail(
            principal,
            TOPIC_AGENT_EXECUTION_DISPATCH,
            json!({
                "session_id": session_id,
                "tenant_id": tenant_id,
                "message": message,
                "preset_id": preset_id,
                "attachment_ids": attachment_ids,
            }),
        )
        .await
}

pub(super) async fn bail_control(
    scoped: &ScopedHostApi,
    principal: &PrincipalContext,
    action: &str,
    session_id: &str,
    tenant_id: &str,
    message: Option<&str>,
) -> RuntimeResult<Option<Value>> {
    let mut payload = json!({
        "action": action,
        "session_id": session_id,
        "tenant_id": tenant_id,
    });
    if let Some(msg) = message {
        payload["message"] = Value::String(msg.to_string());
    }
    scoped
        .events_bail(principal, TOPIC_AGENT_EXECUTION_CONTROL, payload)
        .await
}
