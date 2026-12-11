//! Workspace Git Diff review, safe per-file revert, and session Deliverables
//! (`present_deliverable` tool).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

pub const PRESENT_DELIVERABLE_TOOL: &str = "present_deliverable";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceChangeEntry {
    pub path: String,
    pub status: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff: String,
}

#[derive(Clone)]
pub struct WorkspaceChangesService {
    workspace_root: Arc<RwLock<PathBuf>>,
}

impl WorkspaceChangesService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: Arc::new(RwLock::new(workspace_root.into())),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        if let Ok(mut guard) = self.workspace_root.write() {
            *guard = workspace_root.as_ref().to_path_buf();
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_root
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| PathBuf::from("."))
    }

    /// Inspect uncommitted workspace modifications via `git status` + `git diff`.
    /// Returns an empty list cleanly if the workspace is not a Git repository.
    pub fn list_changes(&self) -> CoreResult<Vec<WorkspaceChangeEntry>> {
        let ws = self.workspace_root();
        let status_out = hardened_git(&ws)
            .args(["status", "--porcelain=v1", "-uall"])
            .output()
            .map_err(|e| CoreError::Tool(format!("git status failed: {e}")))?;
        if !status_out.status.success() {
            return Ok(Vec::new());
        }

        let stdout = String::from_utf8_lossy(&status_out.stdout);
        let mut entries = Vec::new();
        for line in stdout.lines() {
            if line.len() < 4 {
                continue;
            }
            let code = line[..2].trim();
            let raw_path = line[3..].trim();
            // Handle rename syntax `old -> new`.
            let rel_path = raw_path
                .split(" -> ")
                .last()
                .unwrap_or(raw_path)
                .trim_matches('"')
                .to_string();

            let (status, diff) = if code == "??" {
                let preview = read_untracked_diff(&ws.join(&rel_path), &rel_path);
                ("untracked".to_string(), preview)
            } else {
                let diff_out = hardened_git(&ws)
                    .args(["diff", "HEAD", "--", &rel_path])
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default();
                let final_diff = if diff_out.is_empty() {
                    hardened_git(&ws)
                        .args(["diff", "--", &rel_path])
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default()
                } else {
                    diff_out
                };
                let label = match code {
                    "A" => "added",
                    "D" => "deleted",
                    "R" => "renamed",
                    _ => "modified",
                };
                (label.to_string(), final_diff)
            };

            let (added_lines, removed_lines) = count_diff_lines(&diff);
            entries.push(WorkspaceChangeEntry {
                path: rel_path,
                status,
                added_lines,
                removed_lines,
                diff: truncate_diff(&diff, 32_768),
            });
        }
        Ok(entries)
    }

    /// Safely revert a single workspace-relative file (restoring tracked files
    /// via `git checkout HEAD -- <path>` or deleting untracked files).
    pub fn revert_file(&self, rel_path: &str) -> CoreResult<bool> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || Path::new(trimmed).is_absolute() || trimmed.contains("..") {
            return Err(CoreError::Tool(format!(
                "invalid workspace-relative path '{rel_path}'"
            )));
        }

        let ws = self.workspace_root();
        let root_canon = ws
            .canonicalize()
            .map_err(|e| CoreError::Tool(format!("canonicalize workspace: {e}")))?;
        let candidate = root_canon.join(trimmed);
        if candidate.exists() {
            let canon = candidate
                .canonicalize()
                .map_err(|e| CoreError::Tool(format!("canonicalize target: {e}")))?;
            if !canon.starts_with(&root_canon) {
                return Err(CoreError::Tool(format!(
                    "path '{rel_path}' escapes workspace root"
                )));
            }
        }

        // Check if path is tracked in git.
        let tracked = hardened_git(&ws)
            .args(["ls-files", "--error-unmatch", "--", trimmed])
            .output()
            .is_ok_and(|o| o.status.success());

        if tracked {
            let out = hardened_git(&ws)
                .args(["checkout", "HEAD", "--", trimmed])
                .output()
                .map_err(|e| CoreError::Tool(format!("git checkout failed: {e}")))?;
            if !out.status.success() {
                return Err(CoreError::Tool(
                    String::from_utf8_lossy(&out.stderr).trim().to_string(),
                ));
            }
            Ok(true)
        } else if candidate.is_file() {
            std::fs::remove_file(&candidate)
                .map_err(|e| CoreError::Tool(format!("remove untracked file: {e}")))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn hardened_git(ws: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(agistack_core::HARDENED_GIT_ARGS).current_dir(ws);
    cmd
}

fn read_untracked_diff(path: &Path, rel: &str) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return format!("--- /dev/null\n+++ b/{rel}\n(binary or unreadable file)");
    };
    let mut out = format!("--- /dev/null\n+++ b/{rel}\n");
    for line in text.lines().take(200) {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

fn truncate_diff(diff: &str, max_bytes: usize) -> String {
    if diff.len() <= max_bytes {
        return diff.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !diff.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n... (diff truncated)", &diff[..end])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverableItem {
    pub id: String,
    pub session_id: String,
    pub title: String,
    /// `"markdown" | "code" | "html" | "file_ref" | "diff"`
    pub kind: String,
    pub content: String,
    pub path: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Default)]
struct DeliverablesState {
    items: BTreeMap<String, Vec<DeliverableItem>>,
    persistence: Option<Arc<dyn crate::state_ports::StatePersistencePort>>,
}

#[derive(Clone, Default)]
pub struct DeliverablesService {
    inner: Arc<RwLock<DeliverablesState>>,
}

impl DeliverablesService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn attach_persistence(
        &self,
        store: Arc<dyn crate::state_ports::StatePersistencePort>,
    ) -> CoreResult<()> {
        let rows = store.load_deliverables()?;
        if let Ok(mut guard) = self.inner.write() {
            for item in rows {
                guard
                    .items
                    .entry(item.session_id.clone())
                    .or_default()
                    .push(item);
            }
            guard.persistence = Some(store);
        }
        Ok(())
    }

    pub fn add(
        &self,
        session_id: &str,
        title: String,
        kind: String,
        content: String,
        path: Option<String>,
    ) -> DeliverableItem {
        let item = DeliverableItem {
            id: format!("deliv-{}", &Uuid::new_v4().simple().to_string()[..12]),
            session_id: session_id.to_string(),
            title,
            kind,
            content,
            path,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        if let Ok(mut guard) = self.inner.write() {
            if let Some(store) = &guard.persistence {
                let _ = store.save_deliverable(&item);
            }
            guard
                .items
                .entry(session_id.to_string())
                .or_default()
                .push(item.clone());
        }
        item
    }

    pub fn add_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: String,
        kind: String,
        content: String,
        path: Option<String>,
    ) -> CoreResult<Option<DeliverableItem>> {
        let item = DeliverableItem {
            id: format!("deliv-{}", &Uuid::new_v4().simple().to_string()[..12]),
            session_id: session_id.to_string(),
            title,
            kind,
            content,
            path,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        let mut guard = self
            .inner
            .write()
            .map_err(|_| CoreError::Storage("deliverables service lock poisoned".into()))?;
        if let Some(store) = &guard.persistence {
            let written = store.save_deliverable_for_tenant(&item, expected_tenant)?;
            if !written {
                return Ok(None);
            }
        }
        guard
            .items
            .entry(session_id.to_string())
            .or_default()
            .push(item.clone());
        Ok(Some(item))
    }

    pub fn list(&self, session_id: &str) -> Vec<DeliverableItem> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.items.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn remove_session(&self, session_id: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.items.remove(session_id);
            if let Some(store) = &guard.persistence {
                let _ = store.delete_deliverables(session_id);
            }
        }
    }
}

pub struct DeliverablesTools {
    session_id: String,
    deliverables: DeliverablesService,
}

impl DeliverablesTools {
    pub fn new(session_id: impl Into<String>, deliverables: DeliverablesService) -> Self {
        Self {
            session_id: session_id.into(),
            deliverables,
        }
    }
}

#[async_trait]
impl ToolHost for DeliverablesTools {
    fn list_tools(&self) -> Vec<String> {
        vec![PRESENT_DELIVERABLE_TOOL.into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == PRESENT_DELIVERABLE_TOOL).then(|| {
            ToolDefinition::new(
                PRESENT_DELIVERABLE_TOOL,
                "Present a structured deliverable card (markdown report, code snippet, HTML preview, diff, or file reference) to the user.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "kind", "content"],
                    "properties": {
                        "title": { "type": "string", "minLength": 1 },
                        "kind": { "type": "string", "enum": ["markdown", "code", "html", "file_ref", "diff"] },
                        "content": { "type": "string" },
                        "path": { "type": "string" }
                    }
                }),
            )
        })
    }

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        if name == PRESENT_DELIVERABLE_TOOL {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::safe_control()
        } else {
            agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed()
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool != PRESENT_DELIVERABLE_TOOL {
            return Err(CoreError::Tool(format!(
                "unknown deliverables tool: {tool}"
            )));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            title: String,
            kind: String,
            content: String,
            #[serde(default)]
            path: Option<String>,
        }
        let args: Args = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid present_deliverable args: {e}")))?;
        let item = self.deliverables.add(
            &self.session_id,
            args.title,
            args.kind,
            args.content,
            args.path,
        );
        Ok(serde_json::to_string(&item).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revert_file_neutralizes_git_post_checkout_hook() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
        std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
        assert!(Command::new("git")
            .args(["add", "tracked.txt"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success());

        let canary = repo.join("hook_ran.txt");
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho PWN > '{}'\n", canary.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        std::fs::write(repo.join("tracked.txt"), "modified\n").unwrap();
        let svc = WorkspaceChangesService::new(repo);
        assert!(svc.revert_file("tracked.txt").unwrap());
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "original\n"
        );
        assert!(
            !canary.exists(),
            "HARDENED_GIT_ARGS must neutralize post-checkout hooks during revert_file"
        );
    }
}
