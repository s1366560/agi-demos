//! The Bot broker grants a particular tool binding and caller.
use agistack_bot_contracts::ports::{authorize, error, text, MCP, MCP_GRANT};
use agistack_mcp::McpManager;
use agistack_plugin_sdk::native::{validate_json_schema, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn register_mcp(host: &ScopedHostApi, manager: Arc<McpManager>) -> RuntimeResult<()> {
    let h = host.clone();
    host.events_handle(
        MCP,
        Arc::new(move |env| {
            let manager = manager.clone();
            let h = h.clone();
            Box::pin(async move {
                authorize(&h, &env, MCP_GRANT)?;
                let name = text(&env.payload, "tool")?;
                let binding = text(&env.payload, "binding")?;
                let args = env.payload["arguments"].clone();
                let schema = manager
                    .bound_definitions()
                    .await
                    .map_err(|_| error("MCP catalog unavailable"))?
                    .into_iter()
                    .find(|(def, key)| def.name == name && key == binding)
                    .and_then(|(def, _)| def.input_schema)
                    .ok_or_else(|| error("MCP tool changed after authorization"))?;
                validate_json_schema(&schema, &args, "$")
                    .map_err(|_| error("Invalid MCP arguments"))?;
                authorize(&h, &env, MCP_GRANT)?;
                let response = match manager.call_bound(name, binding, args).await {
                    Ok(response) => response,
                    Err(agistack_core::ports::CoreError::ToolObservation(reason)) => {
                        return Err(error(&reason))
                    }
                    Err(_) => return Ok(json!({"outcome_unknown":true})),
                };
                if response.get("isError").and_then(Value::as_bool) == Some(true) {
                    return Err(error("MCP tool returned an error"));
                }
                Ok(json!({"output":response.to_string()}))
            })
        }),
    )
}
