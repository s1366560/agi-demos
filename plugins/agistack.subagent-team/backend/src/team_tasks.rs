//! The scoped provider admits commands. The session owns board state and CAS.
use std::sync::Arc;

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, validate_session_id, AGENT_RUNTIME_PLUGIN_ID,
};
use agistack_plugin_sdk::native::{
    validate_json_schema, EventEnvelope, RuntimeError, RuntimeResult, ScopedHostApi,
};
use agistack_subagent_team_contracts::{task_definition, TEAM_TASK_TOOLS};
use serde_json::{json, Value};

pub(super) fn register(host: &ScopedHostApi) -> RuntimeResult<()> {
    for tool in TEAM_TASK_TOOLS {
        let topic = tool_invoke_topic(tool);
        // A saved pre-migration grant set must not acquire new command permissions.
        if host
            .require_capability(
                host.scope().tenant_id().unwrap_or("*"),
                &format!("event:handle:{topic}"),
            )
            .is_err()
        {
            continue;
        }
        let schema = task_definition(tool)
            .and_then(|def| def.input_schema)
            .ok_or_else(|| RuntimeError::Other(format!("missing schema for {tool}")))?;
        host.events_handle(
            topic,
            Arc::new(move |env| {
                let result = validate(tool, &schema, &env);
                Box::pin(async move { result })
            }),
        )?;
    }
    Ok(())
}

fn validate(tool: &str, schema: &Value, env: &EventEnvelope) -> RuntimeResult<Value> {
    let sid = env.payload["session_id"].as_str().unwrap_or_default();
    if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID
        || env.caller_auth_method != "session_tool"
        || env.user_id != format!("session:{sid}")
        || validate_session_id(sid).is_err()
        || env.payload["tool"] != tool
    {
        return Err(RuntimeError::Other(
            "team command requires a bound session tool".into(),
        ));
    }
    validate_json_schema(schema, &env.payload["arguments"], "$").map_err(RuntimeError::Other)?;
    Ok(json!({"validated":true}))
}
