//! Team task command validation for `agistack.subagent-team`.
use agistack_agent_runtime_contracts::{validate_session_id, AGENT_RUNTIME_PLUGIN_ID};
use agistack_plugin_sdk::{EventEnvelope, PluginError};
use agistack_runtime::validate_json_schema;
use agistack_subagent_team_contracts::task_definition;
use serde_json::{json, Value};

pub(super) fn execute_team_task(tool: &str, env: &EventEnvelope) -> Result<Value, PluginError> {
    let schema = task_definition(tool)
        .and_then(|def| def.input_schema)
        .ok_or_else(|| PluginError::new("missing_schema", format!("missing schema for {tool}")))?;
    bound_session(tool, env)?;
    validate_json_schema(&schema, &env.payload["arguments"], "$")
        .map_err(|e| PluginError::new("invalid_arguments", e))?;
    // Older agents expect just validation and commit the task themselves.
    if env.payload["command_version"] != 1 {
        return Ok(json!({"validated":true}));
    }
    let mut reply = agistack_subagent_team_contracts::task_command::propose(tool, &env.payload)
        .map_err(|e| PluginError::new("task_conflict", e))?;
    if let Some(view) = reply.get_mut("view") {
        if let Some(tasks) = view["tasks"].as_array() {
            let ready = tasks.iter().filter(|task| task["ready"] == true).count();
            view["ready_count"] = json!(ready);
        }
        view["provider_version"] = json!(crate::manifest().version);
    }
    Ok(reply)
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
