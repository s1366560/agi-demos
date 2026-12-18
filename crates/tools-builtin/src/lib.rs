//! `agistack-tools-builtin`: unified, zero-stub first-party tool catalog shared
//! byte-for-byte across local desktop, headless CLI, cloud host, and `agistack-execd`.

pub mod exec_tools;
mod file_commit;
pub mod fs_tools;
pub use file_commit::FileCommitObserver;
pub mod local_fs;
pub mod memory_tools;
pub mod path_guard;
pub mod presenters;
pub mod reference;
mod workspace_fs;
mod workspace_roots;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::fs_port::{FileSystemPort, FsError, FsWriteIntent};
use agistack_core::ports::{
    CoreError, CoreResult, EmbeddingPort, GraphStore, MemoryRepository, ToolHost, VectorIndexPort,
};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{SandboxMode, SubprocessPort};
use async_trait::async_trait;
use serde_json::json;

pub use agistack_core::SandboxMode as BuiltinSandboxMode;
pub use agistack_sandbox_local::os_confinement_available;
pub use exec_tools::{BashExecOptions, SandboxBackendMode, DEFAULT_DOCKER_SANDBOX_IMAGE};
pub use local_fs::{FsLockStripes, LocalFileSystemAdapter};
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

/// Per-call execution overrides allowing concurrent sessions to operate on
/// distinct workspaces, CAS write intents, and scoped subprocess ports without
/// mutating global host state.
#[derive(Default)]
pub struct BuiltinToolCallOptions<'a> {
    pub workspace_root: Option<&'a Path>,
    pub fs_intent: Option<FsWriteIntent>,
    pub subprocess: Option<&'a dyn SubprocessPort>,
}

impl std::fmt::Debug for BuiltinToolCallOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinToolCallOptions")
            .field("workspace_root", &self.workspace_root)
            .field("fs_intent", &self.fs_intent)
            .field("has_subprocess", &self.subprocess.is_some())
            .finish()
    }
}

/// First-party `ToolHost` rooted at `workspace_root` with optional Memory/Vector/Graph stores.
#[derive(Clone)]
pub struct BuiltinToolsHost {
    workspace_roots: Arc<RwLock<Vec<PathBuf>>>,
    project_id: String,
    memories: Option<Arc<dyn MemoryRepository>>,
    vectors: Option<Arc<dyn VectorIndexPort>>,
    embedder: Option<Arc<dyn EmbeddingPort>>,
    graph: Option<Arc<dyn GraphStore>>,
    allow_network: Arc<AtomicBool>,
    sandbox_backend: Arc<RwLock<SandboxBackendMode>>,
    sandbox_mode: Arc<RwLock<SandboxMode>>,
    docker_image: Arc<RwLock<String>>,
    subprocess: Option<Arc<dyn SubprocessPort>>,
    fs_locks: FsLockStripes,
}

impl BuiltinToolsHost {
    pub fn new(workspace_root: impl Into<PathBuf>, project_id: impl Into<String>) -> Self {
        Self {
            workspace_roots: Arc::new(RwLock::new(vec![workspace_root.into()])),
            project_id: project_id.into(),
            memories: None,
            vectors: None,
            embedder: None,
            graph: None,
            allow_network: Arc::new(AtomicBool::new(false)),
            sandbox_backend: Arc::new(RwLock::new(SandboxBackendMode::Local)),
            sandbox_mode: Arc::new(RwLock::new(SandboxMode::WorkspaceWrite)),
            docker_image: Arc::new(RwLock::new(DEFAULT_DOCKER_SANDBOX_IMAGE.to_string())),
            subprocess: None,
            fs_locks: FsLockStripes::new(),
        }
    }

    pub fn with_memory_repo(mut self, repo: Arc<dyn MemoryRepository>) -> Self {
        self.memories = Some(repo);
        self
    }

    pub fn with_vector_index(mut self, vectors: Arc<dyn VectorIndexPort>) -> Self {
        self.vectors = Some(vectors);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn EmbeddingPort>) -> Self {
        self.embedder = Some(embedder);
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

    pub fn with_sandbox_mode(self, mode: SandboxMode) -> Self {
        self.set_sandbox_mode(mode);
        self
    }

    pub fn set_sandbox_mode(&self, mode: SandboxMode) {
        if let Ok(mut guard) = self.sandbox_mode.write() {
            *guard = mode;
        }
    }

    pub fn sandbox_mode(&self) -> SandboxMode {
        self.sandbox_mode
            .read()
            .map(|g| *g)
            .unwrap_or(SandboxMode::WorkspaceWrite)
    }

    pub fn with_subprocess(mut self, port: Arc<dyn SubprocessPort>) -> Self {
        self.subprocess = Some(port);
        self
    }

    pub fn set_allow_network(&self, enabled: bool) {
        self.allow_network.store(enabled, Ordering::Relaxed);
    }

    pub fn allow_network(&self) -> bool {
        self.allow_network.load(Ordering::Relaxed)
    }

    pub fn set_sandbox_backend(&self, mode: SandboxBackendMode) {
        if let Ok(mut guard) = self.sandbox_backend.write() {
            *guard = mode;
        }
    }

    pub fn sandbox_backend(&self) -> SandboxBackendMode {
        self.sandbox_backend
            .read()
            .map(|g| *g)
            .unwrap_or(SandboxBackendMode::Local)
    }

    pub fn set_docker_image(&self, image: impl Into<String>) {
        let trimmed = image.into().trim().to_string();
        if !trimmed.is_empty() {
            if let Ok(mut guard) = self.docker_image.write() {
                *guard = trimmed;
            }
        }
    }

    pub fn docker_image(&self) -> String {
        self.docker_image
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| DEFAULT_DOCKER_SANDBOX_IMAGE.to_string())
    }

    pub fn set_workspace_root(&self, root: impl AsRef<Path>) {
        self.set_workspace_roots(vec![root.as_ref().to_path_buf()]);
    }

    pub fn set_workspace_roots(&self, roots: Vec<PathBuf>) {
        let mut unique = Vec::new();
        for root in roots {
            if !unique.contains(&root) {
                unique.push(root);
            }
        }
        *self
            .workspace_roots
            .write()
            .unwrap_or_else(|e| e.into_inner()) = unique;
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_roots()
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace_roots
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn fs_adapter_for(&self, workspace_root: &Path) -> LocalFileSystemAdapter {
        LocalFileSystemAdapter::with_locks(workspace_root.to_path_buf(), self.fs_locks.clone())
    }

    pub fn presenter() -> Arc<BuiltinToolPresenter> {
        Arc::new(BuiltinToolPresenter)
    }

    /// Execute a builtin tool with per-call workspace root and CAS write intent
    /// WITHOUT mutating `self.workspace_root`.
    pub async fn call_with_options(
        &self,
        tool: &str,
        input_json: &str,
        opts: BuiltinToolCallOptions<'_>,
    ) -> CoreResult<String> {
        self.call_with_roots(tool, input_json, &self.workspace_roots(), opts)
            .await
    }

    /// The caller supplies a trusted, immutable grant snapshot. A per-call
    /// single-root override always replaces the snapshot in its entirety.
    pub async fn call_with_roots(
        &self,
        tool: &str,
        input_json: &str,
        roots: &[PathBuf],
        opts: BuiltinToolCallOptions<'_>,
    ) -> CoreResult<String> {
        let override_root = opts.workspace_root.map(Path::to_path_buf);
        let roots = override_root
            .as_ref()
            .map(std::slice::from_ref)
            .unwrap_or(roots);
        let ws = roots
            .first()
            .ok_or_else(|| CoreError::Tool("no workspace roots configured".into()))?;
        let single = self.fs_adapter_for(ws);
        let multi;
        let fs: &dyn FileSystemPort = if roots.len() > 1
            && matches!(
                tool,
                "read" | "write" | "edit" | "patch" | "list" | "glob" | "grep"
            ) {
            let labeled = workspace_roots::canonical_snapshot(roots).await?;
            multi = workspace_fs::WorkspaceFs::new(labeled, self.fs_locks.clone());
            &multi
        } else {
            &single
        };
        match tool {
            "read" => fs_tools::tool_read_with_fs(fs, input_json).await,
            "write" => {
                let intent = opts.fs_intent.unwrap_or(FsWriteIntent::Unconditional);
                fs_tools::tool_write_with_fs(fs, input_json, intent).await
            }
            "edit" => {
                let expected = match opts.fs_intent {
                    Some(FsWriteIntent::ReplaceIfVersion { ref version }) => Some(version),
                    Some(FsWriteIntent::CreateIfAbsent) => {
                        return Err(FsError::NotObserved {
                            path: String::new(),
                            message: "edit requires reading the existing file first".into(),
                        }
                        .into());
                    }
                    None | Some(FsWriteIntent::Unconditional) => None,
                };
                fs_tools::tool_edit_with_fs(fs, input_json, expected).await
            }
            "list" => fs_tools::tool_list_with_fs(fs, input_json).await,
            "glob" => fs_tools::tool_glob_with_fs(fs, input_json).await,
            "grep" => fs_tools::tool_grep_with_fs(fs, input_json).await,
            "patch" => {
                let expected = match opts.fs_intent {
                    Some(FsWriteIntent::ReplaceIfVersion { ref version }) => Some(version),
                    Some(FsWriteIntent::CreateIfAbsent) => {
                        return Err(FsError::NotObserved {
                            path: String::new(),
                            message: "patch requires reading the existing file first".into(),
                        }
                        .into());
                    }
                    None | Some(FsWriteIntent::Unconditional) => None,
                };
                fs_tools::tool_patch_with_fs(fs, input_json, expected).await
            }
            "bash" => {
                let backend = self.sandbox_backend();
                let image = self.docker_image();
                let subprocess = opts.subprocess.or(self.subprocess.as_deref());
                exec_tools::tool_bash_with_root_options(
                    roots,
                    input_json,
                    BashExecOptions {
                        allow_network: self.allow_network(),
                        backend,
                        sandbox_mode: self.sandbox_mode(),
                        docker_image: &image,
                        subprocess,
                        cancel: None,
                    },
                )
                .await
            }
            "worktree" => {
                let subprocess = opts.subprocess.or(self.subprocess.as_deref());
                exec_tools::tool_worktree_with_roots(
                    roots,
                    input_json,
                    self.sandbox_mode(),
                    subprocess,
                )
                .await
            }
            "web_fetch" => exec_tools::tool_web_fetch(input_json).await,
            "memory_save" => {
                let repo = self
                    .memories
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("memory store not mounted".into()))?;
                memory_tools::tool_memory_save(
                    &self.project_id,
                    repo,
                    self.vectors.as_ref(),
                    self.embedder.as_ref(),
                    input_json,
                )
                .await
            }
            "memory_search" => {
                let repo = self
                    .memories
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("memory store not mounted".into()))?;
                memory_tools::tool_memory_search(
                    &self.project_id,
                    repo,
                    self.vectors.as_ref(),
                    self.embedder.as_ref(),
                    input_json,
                )
                .await
            }
            "graph_query" => {
                let graph = self
                    .graph
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("graph store not mounted".into()))?;
                memory_tools::tool_graph_query(&self.project_id, graph, input_json).await
            }
            "graph_upsert" => {
                let graph = self
                    .graph
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("graph store not mounted".into()))?;
                memory_tools::tool_graph_upsert(&self.project_id, graph, input_json).await
            }
            _ => Err(CoreError::Tool(format!("unknown builtin tool: {tool}"))),
        }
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
            names.push("graph_upsert".into());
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
                        "folder_root": { "type": "string", "minLength": 1, "description": "Exact mounted folder path or workspace label. Defaults to the primary folder." },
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
            "graph_upsert" if self.graph.is_some() => Some(ToolDefinition::new(
                "graph_upsert",
                "Upsert a directed entity relationship into the project knowledge graph.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source", "relation", "target"],
                    "properties": {
                        "source": { "type": "string", "minLength": 1 },
                        "relation": { "type": "string", "minLength": 1 },
                        "target": { "type": "string", "minLength": 1 },
                        "source_type": { "type": "string" },
                        "target_type": { "type": "string" },
                        "fact": { "type": "string" }
                    }
                }),
            )),
            _ => None,
        }
    }

    fn guarantees_read_only(&self, name: &str) -> bool {
        matches!(name, "read" | "list" | "glob" | "grep")
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        match name {
            "read" | "list" | "glob" | "grep" | "web_fetch" | "memory_search" | "graph_query" => {
                ToolRiskMetadata::read_only()
            }
            "write" | "edit" | "patch" | "memory_save" | "graph_upsert" => {
                ToolRiskMetadata::workspace_write()
            }
            "bash" | "worktree" => ToolRiskMetadata::elevated(),
            _ => ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_options(tool, input_json, BuiltinToolCallOptions::default())
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn call_with_options_isolates_concurrent_workspaces_without_mutating_host_default() {
        let ws_default = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        std::fs::write(ws_default.path().join("marker.txt"), "DEFAULT").unwrap();
        std::fs::write(ws_a.path().join("marker.txt"), "ALPHA").unwrap();
        std::fs::write(ws_b.path().join("marker.txt"), "BETA").unwrap();

        let host = BuiltinToolsHost::new(ws_default.path(), "proj-test");
        let read_args = json!({ "path": "marker.txt" }).to_string();
        let (res_a, res_b) = tokio::join!(
            host.call_with_options(
                "read",
                &read_args,
                BuiltinToolCallOptions {
                    workspace_root: Some(ws_a.path()),
                    fs_intent: None,
                    subprocess: None,
                },
            ),
            host.call_with_options(
                "read",
                &read_args,
                BuiltinToolCallOptions {
                    workspace_root: Some(ws_b.path()),
                    fs_intent: None,
                    subprocess: None,
                },
            ),
        );
        let out_a = res_a.unwrap();
        let out_b = res_b.unwrap();
        assert!(out_a.contains("ALPHA"));
        assert!(out_a.contains("\"fs_version\""));
        assert!(out_b.contains("BETA"));
        assert_eq!(host.workspace_root(), ws_default.path());
    }

    #[tokio::test]
    async fn multi_root_dispatch_keeps_cas_guards_and_per_call_confinement() {
        let ws = tempfile::tempdir().unwrap();
        let primary = ws.path().join("web");
        let extra = ws.path().join("api");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(extra.join("x.rs"), "alpha").unwrap();
        std::fs::write(primary.join("y.rs"), "alpha").unwrap();

        let host = BuiltinToolsHost::new(&primary, "proj");
        host.set_workspace_roots(vec![primary.clone(), extra.clone()]);
        let args = r#"{"path":"api/x.rs"}"#;
        let read = host.call("read", args).await.unwrap();
        let value: serde_json::Value = serde_json::from_str(&read).unwrap();
        let version = serde_json::from_value(value["fs_version"].clone()).unwrap();
        for (tool, raw) in [
            ("list", "{}"),
            ("glob", r#"{"pattern":"**/*.rs"}"#),
            ("grep", r#"{"pattern":"alpha"}"#),
        ] {
            let out = host.call(tool, raw).await.unwrap();
            assert!(out.contains("api/x.rs") && out.contains("y.rs"), "{out}");
        }
        let single = BuiltinToolCallOptions {
            workspace_root: Some(&primary),
            ..Default::default()
        };
        assert!(host.call_with_options("read", args, single).await.is_err());
        std::fs::write(extra.join("x.rs"), "bravo").unwrap();
        let fenced = BuiltinToolCallOptions {
            fs_intent: Some(FsWriteIntent::ReplaceIfVersion { version }),
            ..Default::default()
        };
        assert!(host
            .call_with_options("write", r#"{"path":"api/x.rs","content":"new"}"#, fenced)
            .await
            .is_err());
        assert_eq!(
            std::fs::read_to_string(extra.join("x.rs")).unwrap(),
            "bravo"
        );
        assert!(host
            .call("write", r#"{"path":"api/../web/other.rs","content":"new"}"#)
            .await
            .is_err());
        host.set_workspace_roots(vec![]);
        assert!(host.call("read", args).await.is_err());
    }
}
