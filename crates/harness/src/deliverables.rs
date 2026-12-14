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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
}

#[derive(Clone)]
pub struct WorkspaceChangesService {
    workspace_roots: crate::mounted_roots::MountedRoots,
}

impl WorkspaceChangesService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_roots: crate::mounted_roots::MountedRoots::new(vec![workspace_root.into()]),
        }
    }

    pub fn with_roots(workspace_roots: Vec<PathBuf>) -> Self {
        Self {
            workspace_roots: crate::mounted_roots::MountedRoots::new(workspace_roots),
        }
    }

    pub fn set_workspace_root(&self, workspace_root: impl AsRef<Path>) {
        self.set_workspace_roots(vec![workspace_root.as_ref().to_path_buf()]);
    }

    pub fn set_workspace_roots(&self, workspace_roots: Vec<PathBuf>) {
        self.workspace_roots.replace(workspace_roots);
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.workspace_roots()
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        self.workspace_roots.snapshot()
    }

    /// Inspect uncommitted workspace modifications across all mounted folders via
    /// `git status` + `git diff`. Deduplicates files in overlapping mounts
    /// and returns an empty list cleanly for non-Git directories.
    pub fn list_changes(&self) -> CoreResult<Vec<WorkspaceChangeEntry>> {
        let roots = self.workspace_roots();
        let mut entries = Vec::new();
        let mut seen_files = std::collections::BTreeSet::<PathBuf>::new();

        for (folder_name, root_canon) in
            agistack_core::fs_port::workspace::workspace_root_labels(&roots)
        {
            let top_out = hardened_git(&root_canon)
                .args(["rev-parse", "--show-toplevel"])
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

            let folder_root = root_canon.to_string_lossy().into_owned();

            let status_out = hardened_git(&root_canon)
                .args(["status", "--porcelain=v1", "-z", "-uall", "--", "."])
                .output()
                .map_err(|e| CoreError::Tool(format!("git status failed: {e}")))?;
            if !status_out.status.success() {
                continue;
            }

            // Porcelain paths are repository-relative, even when a single
            // subdirectory is mounted. Never preview a sibling or follow a link.
            let mut records = status_out.stdout.split(|b| *b == 0);
            while let Some(record) = records.next() {
                if record.len() < 4 {
                    continue;
                }
                if record[..2].iter().any(|b| matches!(b, b'R' | b'C')) {
                    records.next();
                }
                let Ok(line) = std::str::from_utf8(record) else {
                    continue;
                };
                let code = line[..2].trim();
                let file = repo_root.join(&line[3..]);
                let Ok(relative) = file.strip_prefix(&root_canon) else {
                    continue;
                };
                if !seen_files.insert(file.clone()) {
                    continue;
                }
                let rel_path = relative.to_string_lossy().into_owned();
                let (status, diff) = if code == "??" {
                    let preview = if file.is_symlink() {
                        "(symbolic link)".into()
                    } else {
                        read_untracked_diff(&file, &rel_path)
                    };
                    ("untracked".to_string(), preview)
                } else {
                    let diff_out = hardened_git(&root_canon)
                        .args(["diff", "HEAD", "--", &rel_path])
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let final_diff = if diff_out.is_empty() {
                        hardened_git(&root_canon)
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
                    folder_name: Some(folder_name.clone()),
                    folder_root: Some(folder_root.clone()),
                    revision: None,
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
    /// (or the only folder when `folder_root` is `None`).
    pub fn revert_file_in_folder(
        &self,
        rel_path: &str,
        folder_root: Option<&str>,
    ) -> CoreResult<bool> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || Path::new(trimmed).is_absolute()
            || trimmed.contains("..")
        {
            return Err(CoreError::Tool(format!(
                "invalid workspace-relative path '{rel_path}'"
            )));
        }

        let roots = self.workspace_roots();
        let root_canon = match folder_root.map(str::trim).filter(|s| !s.is_empty()) {
            Some(target_folder) => {
                let target_canon = PathBuf::from(target_folder)
                    .canonicalize()
                    .map_err(|e| CoreError::Tool(format!("invalid folder root: {e}")))?;
                if !roots.contains(&target_canon) {
                    return Err(CoreError::Tool(format!(
                        "folder '{target_folder}' is not mounted in the active workspace"
                    )));
                }
                target_canon
            }
            None if roots.len() > 1 => {
                return Err(CoreError::Tool(
                    "folder_root required for multi-folder revert".into(),
                ))
            }
            None => roots
                .first()
                .cloned()
                .ok_or_else(|| CoreError::Tool("workspace unavailable".into()))?,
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

        if candidate.is_dir() {
            return Err(CoreError::Tool("expected a single file".into()));
        }
        // Check if path is tracked in git.
        let tracked = hardened_git(&root_canon)
            .args(["ls-files", "--error-unmatch", "--", trimmed])
            .output()
            .is_ok_and(|o| o.status.success());

        if tracked {
            let out = hardened_git(&root_canon)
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
    cmd.args(agistack_core::HARDENED_GIT_ARGS)
        .arg("--literal-pathspecs")
        .current_dir(ws);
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
    fn diff_stays_inside_mounted_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        init_git_repo(repo, "private.txt", "outside\n");
        std::fs::write(repo.join("private.txt"), "outside-edited\n").unwrap();
        let mounts = [repo.join("a"), repo.join("b")];
        for folder in &mounts {
            std::fs::create_dir(folder).unwrap();
            std::fs::write(folder.join("文件 -> a.txt"), "local\n").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(repo.join("private.txt"), mounts[0].join("link")).unwrap();
        let svc = WorkspaceChangesService::with_roots(mounts.to_vec());
        let changes = svc.list_changes().unwrap();
        assert_eq!(
            changes.iter().filter(|c| c.path == "文件 -> a.txt").count(),
            2
        );
        assert!(changes.iter().all(|c| !c.diff.contains("outside-edited")));
        assert!(svc
            .revert_file_in_folder("private.txt", repo.to_str())
            .is_err());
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

    #[test]
    fn scope_regression_ambiguous_revert_keeps_untracked_files() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        let b = d.path().join("b");
        for root in [&a, &b] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("same"), "local").unwrap();
        }
        let svc = WorkspaceChangesService::with_roots(vec![a.clone(), b.clone()]);
        assert!(svc.revert_file("same").is_err());
        assert!(svc.revert_file_in_folder("same", b.to_str()).unwrap());
        assert!(a.join("same").exists());
        assert!(!b.join("same").exists());
    }
}
