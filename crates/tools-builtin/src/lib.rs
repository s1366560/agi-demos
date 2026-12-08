//! `agistack-tools-builtin`: unified, zero-stub first-party tool catalog shared
//! byte-for-byte across local desktop, headless CLI, cloud host, and `agistack-execd`.

pub mod exec_tools;
pub mod fs_tools;
pub mod memory_tools;
pub mod path_guard;
pub mod presenters;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agistack_core::ports::{CoreError, CoreResult, GraphStore, MemoryRepository, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::json;

pub use presenters::BuiltinToolPresenter;

/// Strictly read-only tools safe for concurrent parallel execution.
/// Shell (`bash`), writes (`write`, `edit`, `patch`), and `worktree` are NEVER listed here.
pub const CONCURRENCY_SAFE_BUILTIN_TOOLS: &[&str] = &[
    "read",
    "list",
    "glob",
    "grep",
    "web_fetch",
    "memory_search",
    "graph_query",
];

/// First-party `ToolHost` rooted at `workspace_root` with optional Memory/Graph stores.
#[derive(Clone)]
pub struct BuiltinToolsHost {
    workspace_root: PathBuf,
    project_id: String,
    memories: Option<Arc<dyn MemoryRepository>>,
    graph: Option<Arc<dyn GraphStore>>,
    allow_network: Arc<AtomicBool>,
}

impl BuiltinToolsHost {
    pub fn new(workspace_root: impl Into<PathBuf>, project_id: impl Into<String>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            project_id: project_id.into(),
            memories: None,
            graph: None,
            allow_network: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_memory_repo(mut self, repo: Arc<dyn MemoryRepository>) -> Self {
        self.memories = Some(repo);
        self
    }

    pub fn with_graph_store(mut self, graph: Arc<dyn GraphStore>) -> Self {
        self.graph = Some(graph);
        self
    }

    pub fn with_allow_network(mut self, flag: Arc<AtomicBool>) -> Self {
        self.allow_network = flag;
        self
    }

    pub fn set_allow_network(&self, enabled: bool) {
        self.allow_network.store(enabled, Ordering::Relaxed);
    }

    pub fn allow_network(&self) -> bool {
        self.allow_network.load(Ordering::Relaxed)
    }

    pub fn workspace_root(&self) -> &std::path::Path {
        &self.workspace_root
    }

    pub fn presenter() -> Arc<BuiltinToolPresenter> {
        Arc::new(BuiltinToolPresenter)
    }
}

#[async_trait]
impl ToolHost for BuiltinToolsHost {
    fn list_tools(&self) -> Vec<String> {
        let mut names = vec![
            "read".into(),
            "write".into(),
            "edit".into(),
            "list".into(),
            "glob".into(),
            "grep".into(),
            "patch".into(),
            "bash".into(),
            "worktree".into(),
            "web_fetch".into(),
        ];
        if self.memories.is_some() {
            names.push("memory_save".into());
            names.push("memory_search".into());
        }
        if self.graph.is_some() {
            names.push("graph_query".into());
        }
        names
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            "read" => Some(ToolDefinition::new(
                "read",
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
            "write" => Some(ToolDefinition::new(
                "write",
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
            "edit" => Some(ToolDefinition::new(
                "edit",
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
            "list" => Some(ToolDefinition::new(
                "list",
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
            "glob" => Some(ToolDefinition::new(
                "glob",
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
            "grep" => Some(ToolDefinition::new(
                "grep",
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
            "patch" => Some(ToolDefinition::new(
                "patch",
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
            "bash" => Some(ToolDefinition::new(
                "bash",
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
            "worktree" => Some(ToolDefinition::new(
                "worktree",
                "Manage isolated git worktrees with git-filter and hook execution disabled.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["action"],
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "add", "remove"] },
                        "path": { "type": "string" },
                        "branch": { "type": "string" }
                    }
                }),
            )),
            "web_fetch" => Some(ToolDefinition::new(
                "web_fetch",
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
            "memory_save" if self.memories.is_some() => Some(ToolDefinition::new(
                "memory_save",
                "Save a durable semantic memory into the current project.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "content"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "content": { "type": "string", "minLength": 1 },
                        "tags": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            "memory_search" if self.memories.is_some() => Some(ToolDefinition::new(
                "memory_search",
                "Search semantic memories in the current project.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 10 }
                    }
                }),
            )),
            "graph_query" if self.graph.is_some() => Some(ToolDefinition::new(
                "graph_query",
                "Search entities and traverse connected subgraphs in the project knowledge graph.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "depth": { "type": "integer", "minimum": 0, "maximum": 3, "default": 1 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 20, "default": 10 }
                    }
                }),
            )),
            _ => None,
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            "read" => fs_tools::tool_read(&self.workspace_root, input_json),
            "write" => fs_tools::tool_write(&self.workspace_root, input_json),
            "edit" => fs_tools::tool_edit(&self.workspace_root, input_json),
            "list" => fs_tools::tool_list(&self.workspace_root, input_json),
            "glob" => fs_tools::tool_glob(&self.workspace_root, input_json),
            "grep" => fs_tools::tool_grep(&self.workspace_root, input_json),
            "patch" => fs_tools::tool_patch(&self.workspace_root, input_json),
            "bash" => {
                exec_tools::tool_bash(&self.workspace_root, input_json, self.allow_network()).await
            }
            "worktree" => exec_tools::tool_worktree(&self.workspace_root, input_json).await,
            "web_fetch" => exec_tools::tool_web_fetch(input_json).await,
            "memory_save" => {
                let repo = self
                    .memories
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("memory store not mounted".into()))?;
                memory_tools::tool_memory_save(&self.project_id, repo, input_json).await
            }
            "memory_search" => {
                let repo = self
                    .memories
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("memory store not mounted".into()))?;
                memory_tools::tool_memory_search(&self.project_id, repo, input_json).await
            }
            "graph_query" => {
                let graph = self
                    .graph
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("graph store not mounted".into()))?;
                memory_tools::tool_graph_query(&self.project_id, graph, input_json).await
            }
            _ => Err(CoreError::Tool(format!("unknown builtin tool: {tool}"))),
        }
    }
}
