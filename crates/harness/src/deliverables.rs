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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_root: Option<String>,
}

#[derive(Clone)]
pub struct WorkspaceChangesService {
    workspace_roots: Arc<RwLock<Vec<PathBuf>>>,
}

impl WorkspaceChangesService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_roots: Arc::new(RwLock::new(vec![workspace_root.into()])),
        }
    }

    pub fn with_roots(workspace_roots: Vec<PathBuf>) -> Self {
        let mut deduped = Vec::new();
        for r in workspace_roots {
            if !deduped.contains(&r) {
                deduped.push(r);
            }
        }
        if deduped.is_empty() {
            deduped.push(PathBuf::from("."));
        }
        Self {
            workspace_roots: Arc::new(RwLock::new(deduped)),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        self.set_workspace_roots(vec![workspace_root.as_ref().to_path_buf()]);
    }

    pub fn set_workspace_roots(&self, workspace_roots: Vec<PathBuf>) {
        let mut deduped = Vec::new();
        for r in workspace_roots {
            if !deduped.contains(&r) {
                deduped.push(r);
            }
        }
        if deduped.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.workspace_roots.write() {
            *guard = deduped;
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_roots
            .read()
            .ok()
            .and_then(|g| g.first().cloned())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace_roots
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| vec![PathBuf::from(".")])
    }

    /// Inspect uncommitted workspace modifications across all mounted folders via
    /// `git status` + `git diff`. Deduplicates folders sharing a Git repository root
    /// and returns an empty list cleanly for non-Git directories.
    pub fn list_changes(&self) -> CoreResult<Vec<WorkspaceChangeEntry>> {
        let roots = self.workspace_roots();
        let mut entries = Vec::new();
        let mut seen_repos = std::collections::BTreeSet::<PathBuf>::new();

        for ws in roots {
            let root_canon = ws.canonicalize().unwrap_or_else(|_| ws.clone());
            let top_out = Command::new("git")
                .args(["rev-parse", "--show-toplevel"])
                .current_dir(&root_canon)
                .output();
            let repo_root = match top_out {
                Ok(o) if o.status.success() => {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    PathBuf::from(s)
                        .canonicalize()
                        .unwrap_or_else(|_| root_canon.clone())
                }
                _ => continue,
            };
            if !seen_repos.insert(repo_root) {
                continue;
            }

            let folder_name = root_canon
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace")
                .to_string();
            let folder_root = root_canon.to_string_lossy().into_owned();

            let status_out = Command::new("git")
                .args(["status", "--porcelain=v1", "-uall"])
                .current_dir(&root_canon)
                .output()
                .map_err(|e| CoreError::Tool(format!("git status failed: {e}")))?;
            if !status_out.status.success() {
                continue;
            }

            let stdout = String::from_utf8_lossy(&status_out.stdout);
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
                    let preview = read_untracked_diff(&root_canon.join(&rel_path), &rel_path);
                    ("untracked".to_string(), preview)
                } else {
                    let diff_out = Command::new("git")
                        .args(["diff", "HEAD", "--", &rel_path])
                        .current_dir(&root_canon)
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let final_diff = if diff_out.is_empty() {
                        Command::new("git")
                            .args(["diff", "--", &rel_path])
                            .current_dir(&root_canon)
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
                    folder_name: Some(folder_name.clone()),
                    folder_root: Some(folder_root.clone()),
                });
            }
        }
        Ok(entries)
    }

    /// Safely revert a single workspace-relative file (restoring tracked files
    /// via `git checkout HEAD -- <path>` or deleting untracked files).
    pub fn revert_file(&self, rel_path: &str) -> CoreResult<bool> {
        self.revert_file_in_folder(rel_path, None)
    }

    /// Safely revert a workspace-relative file inside an explicit mounted folder
    /// (or the primary folder when `folder_root` is `None`).
    pub fn revert_file_in_folder(
        &self,
        rel_path: &str,
        folder_root: Option<&str>,
    ) -> CoreResult<bool> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || Path::new(trimmed).is_absolute() || trimmed.contains("..") {
            return Err(CoreError::Tool(format!(
                "invalid workspace-relative path '{rel_path}'"
            )));
        }

        let roots = self.workspace_roots();
        let canonical_roots: Vec<PathBuf> =
            roots.iter().filter_map(|r| r.canonicalize().ok()).collect();
        let root_canon = match folder_root.map(str::trim).filter(|s| !s.is_empty()) {
            Some(target_folder) => {
                let target_canon = PathBuf::from(target_folder)
                    .canonicalize()
                    .map_err(|e| CoreError::Tool(format!("invalid folder root: {e}")))?;
                if !canonical_roots.iter().any(|r| r == &target_canon) {
                    return Err(CoreError::Tool(format!(
                        "folder '{target_folder}' is not mounted in the active workspace"
                    )));
                }
                target_canon
            }
            None => self
                .workspace_root()
                .canonicalize()
                .map_err(|e| CoreError::Tool(format!("canonicalize workspace: {e}")))?,
        };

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
        let tracked = Command::new("git")
            .args(["ls-files", "--error-unmatch", "--", trimmed])
            .current_dir(&root_canon)
            .output()
            .is_ok_and(|o| o.status.success());

        if tracked {
            let out = Command::new("git")
                .args(["checkout", "HEAD", "--", trimmed])
                .current_dir(&root_canon)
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
        let persist = if let Ok(mut guard) = self.inner.write() {
            guard
                .items
                .entry(session_id.to_string())
                .or_default()
                .push(item.clone());
            guard.persistence.clone()
        } else {
            None
        };
        if let Some(store) = persist {
            let _ = store.save_deliverable(&item);
        }
        item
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

    fn init_git_repo(dir: &Path, filename: &str, content: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-q"]);
        std::fs::write(dir.join(filename), content).unwrap();
        run(&["add", filename]);
        run(&["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn multi_folder_changes_aggregate_and_revert_scoped_folder() {
        let base =
            std::env::temp_dir().join(format!("agistack-diff-multi-{}", uuid::Uuid::new_v4()));
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        init_git_repo(&repo_a, "README.md", "alpha-orig\n");
        init_git_repo(&repo_b, "README.md", "beta-orig\n");

        std::fs::write(repo_a.join("README.md"), "alpha-edited\n").unwrap();
        std::fs::write(repo_b.join("README.md"), "beta-edited\n").unwrap();

        let svc = WorkspaceChangesService::new(&repo_a);
        svc.set_workspace_roots(vec![repo_a.clone(), repo_b.clone()]);

        let changes = svc.list_changes().unwrap();
        assert_eq!(changes.len(), 2);
        assert!(changes
            .iter()
            .any(|c| c.folder_name.as_deref() == Some("repo-a") && c.path == "README.md"));
        assert!(changes
            .iter()
            .any(|c| c.folder_name.as_deref() == Some("repo-b") && c.path == "README.md"));

        // Revert only repo-b's README.md without touching repo-a.
        let reverted = svc
            .revert_file_in_folder("README.md", Some(repo_b.to_str().unwrap()))
            .unwrap();
        assert!(reverted);
        assert_eq!(
            std::fs::read_to_string(repo_b.join("README.md")).unwrap(),
            "beta-orig\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo_a.join("README.md")).unwrap(),
            "alpha-edited\n"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
