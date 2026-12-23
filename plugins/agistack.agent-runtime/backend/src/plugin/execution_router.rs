//! Shared execution-router bail helpers for `agistack.agent-runtime` HTTP and EventBus entrypoints.

use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

pub(super) const ROUTING_CAPABILITIES: [&str; 2] = [
    "event:request:agent.execution.dispatch",
    "event:request:agent.execution.control",
];

// Pre-routing guests only support local execution. An actual denial for a
// declared operation must still propagate through the scoped API.
pub(super) fn local_only(scoped: &ScopedHostApi) -> bool {
    !scoped
        .manifest()
        .permissions
        .required
        .iter()
        .any(|cap| ROUTING_CAPABILITIES.contains(&cap.as_str()))
}

pub(super) struct BailDispatchInput<'a> {
    pub session_id: &'a str,
    pub tenant_id: &'a str,
    pub message: &'a str,
    pub preset_id: Option<&'a str>,
    pub attachment_ids: &'a [String],
    pub has_overrides: bool,
    pub has_inline_attachments: bool,
}

pub(super) async fn bail_dispatch(
    scoped: &ScopedHostApi,
    principal: &PrincipalContext,
    input: BailDispatchInput<'_>,
) -> RuntimeResult<Option<Value>> {
    if local_only(scoped) {
        return Ok(None);
    }
    let mut payload = json!({
        "session_id": input.session_id,
        "tenant_id": input.tenant_id,
        "message": input.message,
        "preset_id": input.preset_id,
        "attachment_ids": input.attachment_ids,
    });
    if input.has_overrides {
        payload["has_overrides"] = json!(true);
        payload["query_only"] = json!(true);
    }
    if input.has_inline_attachments {
        payload["has_inline_attachments"] = json!(true);
        payload["query_only"] = json!(true);
    }
    let bailed = scoped
        .events_bail(principal, TOPIC_AGENT_EXECUTION_DISPATCH, payload)
        .await?;
    if bailed.is_some() && (input.has_overrides || input.has_inline_attachments) {
        return Err(agistack_plugin_sdk::native::RuntimeError::Other(
            "unsupported remote request: turn overrides and inline attachments require local execution"
                .into(),
        ));
    }
    Ok(bailed)
}

pub(super) async fn bail_control(
    scoped: &ScopedHostApi,
    principal: &PrincipalContext,
    action: &str,
    session_id: &str,
    tenant_id: &str,
    message: Option<&str>,
) -> RuntimeResult<Option<Value>> {
    if local_only(scoped) {
        return Ok(None);
    }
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
