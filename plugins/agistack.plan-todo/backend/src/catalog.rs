use crate::{ExecutionMode, SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL};
use serde_json::{json, Value};

pub(crate) fn blocks_tool(mode: ExecutionMode, name: &str, mutating: bool, elevated: bool) -> bool {
    mode == ExecutionMode::Plan
        && !matches!(name, SUBMIT_PLAN_TOOL | TODO_READ_TOOL | TODO_WRITE_TOOL)
        && (mutating || elevated)
}

pub(crate) fn definition(name: &str) -> Option<(&'static str, Value)> {
    match name {
        SUBMIT_PLAN_TOOL => Some((
            "Submit a structured implementation plan in Markdown for human review and approval before editing files.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "content_markdown"],
                "properties": {
                    "title": { "type": "string", "minLength": 1 },
                    "content_markdown": { "type": "string", "minLength": 1 }
                }
            }),
        )),
        TODO_WRITE_TOOL => Some((
            "Replace the session's live todo checklist with up-to-date items and statuses.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["items"],
                "properties": {
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["id", "content", "status"],
                            "properties": {
                                "id": { "type": "string", "minLength": 1 },
                                "content": { "type": "string", "minLength": 1 },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            }
                        }
                    }
                }
            }),
        )),
        TODO_READ_TOOL => Some((
            "Read the current session's todo checklist.",
            json!({ "type": "object", "additionalProperties": false, "properties": {} }),
        )),
        _ => None,
    }
}
