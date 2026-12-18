//! Closed 4-operation stdio LSP client and `ToolHost` implementation.
//!
//! Matches DeepSeek Harness's disciplined LSP surface:
//! - Exactly 4 read-only semantic operations: `goToDefinition`, `findReferences`,
//!   `goToImplementation`, `hover`.
//! - Strict workspace containment: every queried file path is canonicalized and
//!   verified to reside inside `workspace_root`.
//! - Automatic initialization, document synchronization, request timeouts, and
//!   transparent crash recovery on next request.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use url::Url;

use crate::framing::{read_message, write_message, FramingError};

#[derive(Debug, Error)]
pub enum LspError {
    #[error("path '{0}' escapes workspace root")]
    PathOutsideWorkspace(String),
    #[error("workspace changed since LSP activation")]
    WorkspaceChanged,
    #[error("LSP request timed out after {0}ms")]
    TimedOut(u64),
    #[error("LSP protocol error: {0}")]
    Protocol(String),
    #[error("LSP framing error: {0}")]
    Framing(#[from] FramingError),
    #[error("LSP I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LspOperation {
    GoToDefinition,
    FindReferences,
    GoToImplementation,
    Hover,
}

impl LspOperation {
    pub const fn method(self) -> &'static str {
        match self {
            Self::GoToDefinition => "textDocument/definition",
            Self::FindReferences => "textDocument/references",
            Self::GoToImplementation => "textDocument/implementation",
            Self::Hover => "textDocument/hover",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub language_id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub workspace_root: PathBuf,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
}

fn default_request_timeout_ms() -> u64 {
    15_000
}

struct RunningServer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    opened_uris: BTreeSet<String>,
}

/// Thread-safe stdio LSP host with lazy startup, workspace containment, and crash restart.
pub struct LspHost {
    config: LspServerConfig,
    workspace_canon: PathBuf,
    #[cfg(unix)]
    workspace_handle: std::fs::File,
    next_id: AtomicI64,
    state: Mutex<Option<RunningServer>>,
}

impl LspHost {
    pub fn new(config: LspServerConfig) -> Result<Self, LspError> {
        let workspace_canon = std::fs::canonicalize(&config.workspace_root)?;
        if !workspace_canon.is_dir() {
            return Err(LspError::WorkspaceChanged);
        }
        Ok(Self {
            config,
            #[cfg(unix)]
            workspace_handle: std::fs::File::open(&workspace_canon)?,
            workspace_canon,
            next_id: AtomicI64::new(1),
            state: Mutex::new(None),
        })
    }

    pub fn resolve_workspace_file(&self, file_path: &str) -> Result<PathBuf, LspError> {
        self.check_workspace()?;
        let candidate = Path::new(file_path);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.workspace_canon.join(candidate)
        };
        let canon = std::fs::canonicalize(&joined)?;
        if !canon.starts_with(&self.workspace_canon) {
            return Err(LspError::PathOutsideWorkspace(file_path.to_string()));
        }
        Ok(canon)
    }

    fn check_workspace(&self) -> Result<(), LspError> {
        if std::fs::canonicalize(&self.config.workspace_root)? != self.workspace_canon {
            return Err(LspError::WorkspaceChanged);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let current = std::fs::metadata(&self.workspace_canon)?;
            let pinned = self.workspace_handle.metadata()?;
            if (current.dev(), current.ino()) != (pinned.dev(), pinned.ino()) {
                return Err(LspError::WorkspaceChanged);
            }
        }
        Ok(())
    }

    async fn ensure_started<'a>(
        &self,
        slot: &'a mut Option<RunningServer>,
    ) -> Result<&'a mut RunningServer, LspError> {
        let need_restart = match slot.as_mut() {
            Some(srv) => srv.child.try_wait().ok().flatten().is_some(),
            None => true,
        };
        if need_restart {
            if let Some(mut old) = slot.take() {
                let _ = old.child.kill().await;
            }
            let srv = self.spawn_and_initialize().await?;
            *slot = Some(srv);
        }
        Ok(slot.as_mut().expect("server just started"))
    }

    async fn spawn_and_initialize(&self) -> Result<RunningServer, LspError> {
        let mut child = Command::new(&self.config.command)
            .args(&self.config.args)
            .current_dir(&self.workspace_canon)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Protocol("missing server stdin".into()))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| LspError::Protocol("missing server stdout".into()))?,
        );

        let mut srv = RunningServer {
            child,
            stdin,
            stdout,
            opened_uris: BTreeSet::new(),
        };

        let root_uri = Url::from_file_path(&self.workspace_canon)
            .map_err(|_| LspError::Protocol("invalid workspace file URI".into()))?
            .to_string();

        let init_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "hover": { "contentFormat": ["markdown", "plaintext"] },
                        "definition": { "linkSupport": true },
                        "references": {},
                        "implementation": { "linkSupport": true }
                    }
                }
            }
        });
        write_message(&mut srv.stdin, &init_req).await?;
        let _ = self.read_response(&mut srv, init_id).await?;

        let initialized = json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        });
        write_message(&mut srv.stdin, &initialized).await?;
        Ok(srv)
    }

    async fn read_response(
        &self,
        srv: &mut RunningServer,
        expected_id: i64,
    ) -> Result<Value, LspError> {
        let timeout = Duration::from_millis(self.config.request_timeout_ms.max(100));
        tokio::time::timeout(timeout, async {
            loop {
                let msg = read_message(&mut srv.stdout).await?;
                if msg.get("id").and_then(Value::as_i64) == Some(expected_id) {
                    if let Some(err) = msg.get("error") {
                        return Err(LspError::Protocol(err.to_string()));
                    }
                    return msg
                        .get("result")
                        .cloned()
                        .ok_or_else(|| LspError::Protocol("response missing result".into()));
                }
            }
        })
        .await
        .map_err(|_| LspError::TimedOut(self.config.request_timeout_ms))?
    }

    /// Execute one of the 4 closed read-only LSP operations at 1-based `(line, character)`.
    pub async fn query(
        &self,
        operation: LspOperation,
        file_path: &str,
        line_1based: u32,
        character_1based: u32,
    ) -> Result<Value, LspError> {
        let mut guard = self.state.lock().await;
        let canon = self.resolve_workspace_file(file_path)?;
        let uri = Url::from_file_path(&canon)
            .map_err(|_| LspError::Protocol("cannot convert path to file URI".into()))?
            .to_string();

        let srv = self.ensure_started(&mut guard).await?;

        if !srv.opened_uris.contains(&uri) {
            let text = tokio::fs::read_to_string(&canon).await?;
            if self.resolve_workspace_file(file_path)? != canon {
                return Err(LspError::WorkspaceChanged);
            }
            let did_open = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.config.language_id,
                        "version": 1,
                        "text": text,
                    }
                }
            });
            write_message(&mut srv.stdin, &did_open).await?;
            srv.opened_uris.insert(uri.clone());
        }

        let req_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut params = json!({
            "textDocument": { "uri": uri },
            "position": {
                "line": line_1based.saturating_sub(1),
                "character": character_1based.saturating_sub(1),
            }
        });
        if operation == LspOperation::FindReferences {
            params["context"] = json!({ "includeDeclaration": true });
        }

        let req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": operation.method(),
            "params": params,
        });

        if let Err(err) = write_message(&mut srv.stdin, &req).await {
            *guard = None;
            return Err(err.into());
        }

        match self.read_response(srv, req_id).await {
            Ok(result) => {
                self.check_workspace()?;
                Ok(result)
            }
            Err(err) => {
                *guard = None;
                Err(err)
            }
        }
    }

    pub fn tool_definition() -> ToolDefinition {
        ToolDefinition::new(
            "lsp",
            "Read-only code intelligence via LSP: goToDefinition, findReferences, goToImplementation, or hover (1-based line and character).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["operation", "file_path", "line", "character"],
                "properties": {
                    "operation": {
                        "type": "string",
                        "enum": ["goToDefinition", "findReferences", "goToImplementation", "hover"]
                    },
                    "file_path": { "type": "string", "minLength": 1 },
                    "line": { "type": "integer", "minimum": 1 },
                    "character": { "type": "integer", "minimum": 1 }
                }
            }),
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LspToolArgs {
    operation: LspOperation,
    file_path: String,
    line: u32,
    character: u32,
}

#[async_trait]
impl ToolHost for LspHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["lsp".to_string()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "lsp").then(Self::tool_definition)
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        if name == "lsp" {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
        } else {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool != "lsp" {
            return Err(CoreError::Tool(format!("unknown lsp tool: {tool}")));
        }
        let args: LspToolArgs = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid lsp arguments: {e}")))?;
        let result = self
            .query(args.operation, &args.file_path, args.line, args.character)
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        serde_json::to_string(&result).map_err(|e| CoreError::Tool(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_escaping_workspace_root() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.rs");
        std::fs::write(&outside_file, "fn secret() {}").unwrap();

        let host = LspHost::new(LspServerConfig {
            language_id: "rust".into(),
            command: "/bin/true".into(),
            args: vec![],
            workspace_root: ws.path().to_path_buf(),
            request_timeout_ms: 1000,
        })
        .unwrap();

        let err = host
            .resolve_workspace_file(&outside_file.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, LspError::PathOutsideWorkspace(_)));
    }
}

#[cfg(all(test, unix))]
mod binding_tests {
    use super::*;

    #[test]
    fn same_path_recreated_is_not_the_authorized_root() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let host = LspHost::new(LspServerConfig {
            language_id: "c".into(),
            command: "/bin/true".into(),
            args: vec![],
            workspace_root: root.clone(),
            request_timeout_ms: 1000,
        })
        .unwrap();
        std::fs::rename(&root, parent.path().join("original")).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("main.c"), "replacement").unwrap();
        assert!(host.resolve_workspace_file("main.c").is_err());
    }
}
