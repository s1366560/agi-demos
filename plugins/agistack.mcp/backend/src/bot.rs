//! A stored Bot grant covers a particular endpoint and tool schema.
use agistack_bot_contracts::ports::error;
use agistack_mcp::McpManager;
use agistack_plugin_sdk::native::{validate_json_schema, RuntimeResult};
use serde_json::Value;

pub(crate) async fn validate(
    manager: &McpManager,
    name: &str,
    binding: Option<&str>,
    args: &Value,
) -> RuntimeResult<()> {
    let schema = manager
        .bound_definitions()
        .await
        .map_err(|_| error("MCP catalog unavailable"))?
        .into_iter()
        .find(|(def, key)| def.name == name && Some(key.as_str()) == binding)
        .and_then(|(def, _)| def.input_schema)
        .ok_or_else(|| error("MCP tool changed after authorization"))?;
    validate_json_schema(&schema, args, "$").map_err(|_| error("Invalid MCP arguments"))
}
