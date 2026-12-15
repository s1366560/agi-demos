use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use crate::{
    PlanService, TodoItem, TodoService, TodoStatus, SUBMIT_PLAN_TOOL, TODO_READ_TOOL,
    TODO_WRITE_TOOL,
};

/// Session-scoped tool host exposing `submit_plan`, `todo_write`, and `todo_read`.
pub struct PlanTodoTools {
    session_id: String,
    plans: PlanService,
    todos: TodoService,
}

impl PlanTodoTools {
    pub fn new(session_id: impl Into<String>, plans: PlanService, todos: TodoService) -> Self {
        Self {
            session_id: session_id.into(),
            plans,
            todos,
        }
    }
}

#[async_trait]
impl ToolHost for PlanTodoTools {
    fn list_tools(&self) -> Vec<String> {
        vec![
            SUBMIT_PLAN_TOOL.into(),
            TODO_WRITE_TOOL.into(),
            TODO_READ_TOOL.into(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            SUBMIT_PLAN_TOOL => Some(ToolDefinition::new(
                SUBMIT_PLAN_TOOL,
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
            TODO_WRITE_TOOL => Some(ToolDefinition::new(
                TODO_WRITE_TOOL,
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
            TODO_READ_TOOL => Some(ToolDefinition::new(
                TODO_READ_TOOL,
                "Read the current session's todo checklist.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            _ => None,
        }
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        match name {
            TODO_READ_TOOL => agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only(),
            SUBMIT_PLAN_TOOL | TODO_WRITE_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::safe_control()
            }
            _ => agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            SUBMIT_PLAN_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    title: String,
                    content_markdown: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid submit_plan args: {e}")))?;
                let doc =
                    self.plans
                        .submit_plan(&self.session_id, args.title, args.content_markdown);
                Ok(serde_json::to_string(&doc).unwrap_or_default())
            }
            TODO_WRITE_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    items: Vec<TodoItem>,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid todo_write args: {e}")))?;
                self.todos.replace(&self.session_id, args.items.clone());
                let completed = args
                    .items
                    .iter()
                    .filter(|i| i.status == TodoStatus::Completed)
                    .count();
                Ok(json!({
                    "total": args.items.len(),
                    "completed": completed,
                    "items": args.items,
                })
                .to_string())
            }
            TODO_READ_TOOL => {
                let items = self.todos.list(&self.session_id);
                Ok(json!({ "items": items }).to_string())
            }
            other => Err(CoreError::Tool(format!("unknown plan/todo tool: {other}"))),
        }
    }
}
