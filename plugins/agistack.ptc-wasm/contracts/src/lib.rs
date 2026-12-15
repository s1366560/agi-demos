//! Schema shared by the PTC guest and the programmatic tool dispatcher.
use agistack_core::tool_definition::ToolDefinition;
use serde_json::json;

pub const RUN_CODE_TOOL: &str = "run_code";

pub fn run_code_definition() -> ToolDefinition {
    ToolDefinition::new(
            RUN_CODE_TOOL,
            "Execute an async JavaScript (ES2023) transformation program inside a zero-ambient-authority QuickJS-NG WASM sandbox with `tools.<name>(args)` access to permitted tools (including `spill_read` and `spill_grep`).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["source"],
                "properties": {
                    "program_id": { "type": "string", "minLength": 1 },
                    "source": { "type": "string", "minLength": 1 },
                    "input": {},
                    "allowed_tools": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "max_tool_calls": { "type": "integer", "minimum": 1, "maximum": 64 }
                }
            }),
        )
}
