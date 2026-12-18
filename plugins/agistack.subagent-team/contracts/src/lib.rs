//! Public agistack.subagent-team contracts.

pub mod task_command;

pub const TOPIC_AGENT_SUBAGENT_SPAWN: &str = "agent.subagent.spawn";
pub const TOPIC_AGENT_SUBAGENT_LIST: &str = "agent.subagent.list";
pub const TOPIC_AGENT_SUBAGENT_WAIT: &str = "agent.subagent.wait";
pub const TOPIC_AGENT_SUBAGENT_CANCEL: &str = "agent.subagent.cancel";

pub const SPAWN_SUBAGENT_TOOL: &str = "spawn_subagent";
pub const WAIT_SUBAGENT_TOOL: &str = "wait_subagent";
pub const LIST_SUBAGENTS_TOOL: &str = "list_subagents";
pub const CANCEL_SUBAGENT_TOOL: &str = "cancel_subagent";
pub const TEAM_TASK_CREATE_TOOL: &str = "team_task_create";
pub const TEAM_TASK_UPDATE_TOOL: &str = "team_task_update";
pub const TEAM_TASK_LIST_TOOL: &str = "team_task_list";

pub const TEAM_TASK_TOOLS: [&str; 3] = [
    TEAM_TASK_CREATE_TOOL,
    TEAM_TASK_UPDATE_TOOL,
    TEAM_TASK_LIST_TOOL,
];

/// Shared schema for tool discovery and command validation by a mounted provider.
pub fn task_definition(name: &str) -> Option<agistack_core::tool_definition::ToolDefinition> {
    use agistack_core::tool_definition::ToolDefinition;
    use serde_json::json;
    match name {
            TEAM_TASK_CREATE_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_CREATE_TOOL,
                "Create a new DAG-tracked team task in Pending state with optional dependencies and write scopes.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["subject"],
                    "properties": {
                        "id": { "type": "string" },
                        "subject": { "type": "string", "minLength": 1 },
                        "description": { "type": "string" },
                        "blocked_by": { "type": "array", "items": { "type": "string" } },
                        "write_scopes": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            TEAM_TASK_UPDATE_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_UPDATE_TOOL,
                "Update an existing team task with optimistic CAS revision validation (pending -> in_progress -> completed).",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "expected_revision", "status"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "expected_revision": { "type": "integer", "minimum": 1 },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "deleted"] },
                        "owner_id": { "type": "string" },
                        "owner_name": { "type": "string" },
                        "description": { "type": "string" },
                        "blocked_by": { "type": "array", "items": { "type": "string" } },
                        "write_scopes": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            TEAM_TASK_LIST_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_LIST_TOOL,
                "List all visible team DAG tasks, readiness status, and write-scope overlap warnings.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
        _=>None,
    }
}
