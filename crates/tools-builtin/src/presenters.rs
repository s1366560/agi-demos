//! Declarative tool-owned `ToolPresenter` producing `ToolCardView` cards
//! (`Diff`, `Terminal`, `Search`, `Generic`) for the unified React UI.

use memstack_core::agent::tool_pipeline::{ToolCardView, ToolPresenter};
use serde_json::Value;

#[derive(Debug, Default, Clone, Copy)]
pub struct BuiltinToolPresenter;

impl ToolPresenter for BuiltinToolPresenter {
    fn present_call(&self, name: &str, args: &Value) -> Option<ToolCardView> {
        match name {
            "bash" => Some(ToolCardView::Terminal {
                title: "Shell".into(),
                command: args
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                exit_code: None,
            }),
            "write" | "edit" | "patch" => Some(ToolCardView::Diff {
                title: name.to_string(),
                path: args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                added_lines: 0,
                removed_lines: 0,
            }),
            "grep" | "glob" | "memory_search" | "graph_query" => Some(ToolCardView::Search {
                title: name.to_string(),
                query: args
                    .get("pattern")
                    .or_else(|| args.get("query"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                hit_count: 0,
            }),
            _ => None,
        }
    }

    fn present_result(
        &self,
        name: &str,
        args: &Value,
        output_json: &str,
        is_error: bool,
    ) -> Option<ToolCardView> {
        let parsed: Value = serde_json::from_str(output_json).unwrap_or(Value::Null);
        match name {
            "bash" => Some(ToolCardView::Terminal {
                title: if is_error { "Shell (Error)" } else { "Shell" }.into(),
                command: args
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                exit_code: parsed
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .map(|c| c as i32),
            }),
            "write" | "edit" | "patch" => Some(ToolCardView::Diff {
                title: name.to_string(),
                path: args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                added_lines: parsed
                    .get("added_lines")
                    .or_else(|| parsed.get("lines_written"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize,
                removed_lines: parsed
                    .get("removed_lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize,
            }),
            "grep" | "glob" | "memory_search" | "graph_query" => Some(ToolCardView::Search {
                title: name.to_string(),
                query: args
                    .get("pattern")
                    .or_else(|| args.get("query"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                hit_count: parsed
                    .get("count")
                    .or_else(|| parsed.get("seed_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize,
            }),
            _ => None,
        }
    }
}
