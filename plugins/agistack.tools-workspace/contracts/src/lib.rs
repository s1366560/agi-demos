//! Model-visible metadata only. Native tools retain all execution authority.
use serde_json::{json, Value};

pub fn definition(name: &str) -> Option<(&'static str, Value)> {
    match name {
        "read" => Some((
            "Read a workspace file with 1-based line numbers, offset_line, and limit_lines.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "offset_line": { "type": "integer", "minimum": 1, "default": 1 },
                    "limit_lines": { "type": "integer", "minimum": 1, "maximum": 2000, "default": 400 }
                }
            }),
        )),
        "write" => Some((
            "Atomically write a file inside the workspace (refuses symlinks and path escapes).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "content": { "type": "string" }
                }
            }),
        )),
        "edit" => Some((
            "Replace an exact unique string (or all occurrences with replace_all=true) inside a workspace file.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "old_text", "new_text"],
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "old_text": { "type": "string", "minLength": 1 },
                    "new_text": { "type": "string" },
                    "replace_all": { "type": "boolean", "default": false }
                }
            }),
        )),
        "list" => Some((
            "List files and directories inside the workspace.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string", "default": "." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 6, "default": 2 }
                }
            }),
        )),
        "glob" => Some((
            "Find files matching a relative glob pattern inside the workspace.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "minLength": 1 }
                }
            }),
        )),
        "grep" => Some((
            "Search workspace text files with a regular expression.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "minLength": 1 },
                    "path": { "type": "string", "default": "." },
                    "max_matches": { "type": "integer", "minimum": 1, "maximum": 200, "default": 100 }
                }
            }),
        )),
        "patch" => Some((
            "Apply a unified diff hunk in-process to a workspace file.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "unified_diff"],
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "unified_diff": { "type": "string", "minLength": 1 }
                }
            }),
        )),
        "bash" => Some((
            "Execute a command in the OS-confined local sandbox with scrubbed environment and process-group timeout.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "minLength": 1 },
                    "cwd": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 500, "maximum": 120000 }
                }
            }),
        )),
        "worktree" => Some((
            "Manage isolated git worktrees with git-filter and hook execution disabled.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "remove"] },
                    "folder_root": { "type": "string", "minLength": 1, "description": "Exact mounted folder path or workspace label. Defaults to the primary folder." },
                    "path": { "type": "string" },
                    "branch": { "type": "string" }
                }
            }),
        )),
        "web_fetch" => Some((
            "Fetch a public HTTP/HTTPS resource with SSRF private-network blocking.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": {
                    "url": { "type": "string", "minLength": 1 },
                    "max_bytes": { "type": "integer", "minimum": 1024, "maximum": 262144 }
                }
            }),
        )),
        _ => None,
    }
}

#[test]
fn workspace_schemas_exclude_privileged_fields() {
    let (_, schema) = definition("write").unwrap();
    assert_eq!(schema["required"], json!(["path", "content"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"].get("fs_guard").is_none());
    assert!(definition("memory_save").is_none());
}
