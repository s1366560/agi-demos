//! Team task command validation for `agistack.subagent-team`.
use agistack_agent_runtime_contracts::{validate_session_id, AGENT_RUNTIME_PLUGIN_ID};
use agistack_plugin_sdk::{EventEnvelope, PluginError};
use agistack_runtime::validate_json_schema;
use agistack_subagent_team_contracts::task_definition;
use serde_json::{json, Value};

pub(super) fn validate_team_task(tool: &str, env: &EventEnvelope) -> Result<Value, PluginError> {
    let schema = task_definition(tool)
        .and_then(|def| def.input_schema)
        .ok_or_else(|| PluginError::new("missing_schema", format!("missing schema for {tool}")))?;
    bound_session(tool, env)?;
    validate_json_schema(&schema, &env.payload["arguments"], "$")
        .map_err(|e| PluginError::new("invalid_arguments", e))?;
    Ok(json!({"validated": true}))
}

pub(super) fn bound_session<'a>(
    tool: &str,
    env: &'a EventEnvelope,
) -> Result<&'a str, PluginError> {
    let sid = env.payload["session_id"].as_str().unwrap_or_default();
    if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID
        || env.caller_auth_method != "session_tool"
        || env.user_id != format!("session:{sid}")
        || validate_session_id(sid).is_err()
        || env.payload["tool"] != tool
    {
        return Err(PluginError::new(
            "permission_denied",
            "team command requires a bound session tool",
        ));
    }
    Ok(sid)
}
