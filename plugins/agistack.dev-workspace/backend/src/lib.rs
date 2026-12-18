//! Multi-folder workspace state, scoped Git inspection and per-file revert.
#[cfg(feature = "in-host")]
mod adapter;
#[cfg(feature = "in-host")]
mod desktop;
#[cfg(feature = "in-host")]
pub mod filesystem;
#[cfg(feature = "in-host")]
mod ports;
#[cfg(feature = "in-host")]
mod terminal_ws;
#[cfg(feature = "in-host")]
mod terminals;
#[cfg(feature = "in-host")]
pub mod workspace_sync;
#[cfg(feature = "in-host")]
pub use desktop::{DevWorkspaceFactory, DevWorkspacePlugin};
#[cfg(feature = "in-host")]
pub use ports::{DesktopPort, TerminalPort};
#[cfg(feature = "in-host")]
mod registry;
#[cfg(feature = "in-host")]
pub use registry::{validated_folders, WorkspaceFolderPort, WorkspaceRegistryState};
#[cfg(feature = "in-host")]
mod routes;
#[cfg(feature = "in-host")]
pub use routes::{checked_roots, WorkspaceRoutes};
#[cfg(feature = "in-host")]
mod version;
#[cfg(feature = "in-host")]
pub use agistack_dev_workspace_contracts::ReviewResponse;
#[cfg(feature = "in-host")]
use agistack_dev_workspace_contracts::{RevertFileRequest, WorkspaceSnapshot};
#[cfg(feature = "in-host")]
use version::{safe_path, version};
#[cfg(all(test, feature = "in-host"))]
mod tests;

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;

#[cfg(feature = "in-host")]
use agistack_core::ports::{CoreError, CoreResult};
#[cfg(feature = "in-host")]
pub use agistack_dev_workspace_contracts::WorkspaceChangeDto as WorkspaceChangeEntry;
#[cfg(feature = "in-host")]
use std::path::{Path, PathBuf};
#[cfg(feature = "in-host")]
use std::process::Command;

/// Bound once to a trusted mount snapshot. No paths from a review request
/// become mounts, and a symlink replacement invalidates the whole binding.
#[cfg(feature = "in-host")]
#[derive(Clone)]
pub struct WorkspaceChangesService {
    snapshot: WorkspaceSnapshot,
}

#[cfg(feature = "in-host")]
impl WorkspaceChangesService {
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self::with_roots(vec![workspace_root.into()])
    }

    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        let roots = roots
            .into_iter()
            .map(|r| r.canonicalize().ok()?.into_os_string().into_string().ok())
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default();
        Self::from_snapshot(WorkspaceSnapshot {
            workspace_id: uuid::Uuid::new_v4().to_string(),
            revision: 1,
            root: roots.first().cloned().unwrap_or_default(),
            roots,
        })
    }

    /// The workspace authority must hold this binding stable during review.
    pub fn from_snapshot(snapshot: WorkspaceSnapshot) -> Self {
        Self { snapshot }
    }

    fn workspace_roots(&self) -> Vec<PathBuf> {
        let roots = self
            .snapshot
            .roots
            .iter()
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        if self.snapshot.workspace_id.is_empty()
            || self.snapshot.revision == 0
            || !self.snapshot.roots.contains(&self.snapshot.root)
            || !roots
                .iter()
                .all(|r| r.is_dir() && r.canonicalize().as_ref().ok() == Some(r))
        {
            return vec![];
        }
        roots
    }

    pub fn review(
        &self,
        file: Option<&RevertFileRequest>,
        authorized: impl Fn() -> bool,
    ) -> ReviewResponse {
        if !authorized() {
            return ReviewResponse::Forbidden;
        }
        let roots = self.workspace_roots();
        if roots.is_empty() {
            return ReviewResponse::Unavailable;
        }
        let Some(file) = file else {
            return match self.list_changes() {
                Ok(_) if !authorized() => ReviewResponse::Forbidden,
                Ok(entries) if roots == self.workspace_roots() => ReviewResponse::Changes(entries),
                _ => ReviewResponse::Unavailable,
            };
        };
        let Some(expected) = &file.file_version else {
            return ReviewResponse::Conflict;
        };
        if file.revision != Some(self.snapshot.revision) {
            return ReviewResponse::Conflict;
        }
        let root = match file.folder_root.as_deref() {
            Some(folder) => match roots.iter().find(|r| r.to_str() == Some(folder)) {
                Some(root) => root,
                None => return ReviewResponse::Conflict,
            },
            None if roots.len() == 1 => &roots[0],
            None => return ReviewResponse::InvalidPath,
        };
        let Some(candidate) = safe_path(root, &file.path) else {
            return ReviewResponse::InvalidPath;
        };
        // Only affected paths from Git status may be reverted. Never interpret
        // a Git error, ignored file or a path missing from the index as untracked.
        let Ok(current) = self.inspect(Some((root, &file.path))) else {
            return ReviewResponse::Unavailable;
        };
        let [entry] = current.as_slice() else {
            return ReviewResponse::Conflict;
        };
        if entry.file_version.as_ref() != Some(expected) || roots != self.workspace_roots() {
            return ReviewResponse::Conflict;
        }
        if !authorized() {
            return ReviewResponse::Forbidden;
        }
        let success = if entry.status == "untracked" {
            std::fs::remove_file(candidate).is_ok()
        } else {
            hardened_git(root)
                .args(["checkout", "HEAD", "--", &file.path])
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if success {
            ReviewResponse::Reverted {
                path: file.path.clone(),
                reverted: true,
            }
        } else {
            ReviewResponse::Unavailable
        }
    }

    /// Inspect uncommitted workspace modifications across all mounted folders via
    /// `git status` + `git diff`. Deduplicates files in overlapping mounts
    /// and returns an empty list cleanly for non-Git directories.
    pub fn list_changes(&self) -> CoreResult<Vec<WorkspaceChangeEntry>> {
        self.inspect(None)
    }

    fn inspect(&self, filter: Option<(&Path, &str)>) -> CoreResult<Vec<WorkspaceChangeEntry>> {
        let roots = self.workspace_roots();
        let mut entries = Vec::new();
        let mut seen_files = std::collections::BTreeSet::<PathBuf>::new();

        for (folder_name, root_canon) in
            agistack_core::fs_port::workspace::workspace_root_labels(&roots)
        {
            if filter.is_some_and(|(folder, _)| folder != root_canon) {
                continue;
            }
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
                if filter.is_some_and(|(_, path)| path != rel_path)
                    || safe_path(&root_canon, &rel_path).is_none()
                {
                    continue;
                }
                let file_version = version(&self.snapshot, &root_canon, &rel_path, code)?;
                let (status, diff) = if code == "??" {
                    let preview = if file.is_symlink() {
                        "(symbolic link)".into()
                    } else {
                        read_untracked_diff(&file, &rel_path)
                    };
                    ("untracked".to_string(), preview)
                } else {
                    let diff_out = hardened_git(&root_canon)
                        .args([
                            "diff",
                            "--no-ext-diff",
                            "--no-textconv",
                            "HEAD",
                            "--",
                            &rel_path,
                        ])
                        .output()
                        .ok()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default();
                    let final_diff = if diff_out.is_empty() {
                        hardened_git(&root_canon)
                            .args(["diff", "--no-ext-diff", "--no-textconv", "--", &rel_path])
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

                // A concurrent edit cannot receive the token of another preview.
                if version(&self.snapshot, &root_canon, &rel_path, code)? != file_version {
                    return Err(CoreError::Tool("file changed during preview".into()));
                }
                let (added_lines, removed_lines) = count_diff_lines(&diff);
                entries.push(WorkspaceChangeEntry {
                    path: rel_path,
                    status,
                    added_lines,
                    removed_lines,
                    diff: truncate_diff(&diff, 32_768),
                    folder_name: Some(folder_name.clone()),
                    folder_root: Some(folder_root.clone()),
                    revision: Some(self.snapshot.revision),
                    file_version: Some(file_version),
                });
            }
        }
        Ok(entries)
    }
}

#[cfg(feature = "in-host")]
fn hardened_git(ws: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(agistack_core::HARDENED_GIT_ARGS)
        .arg("--literal-pathspecs")
        .current_dir(ws);
    cmd
}

#[cfg(feature = "in-host")]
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

#[cfg(feature = "in-host")]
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

#[cfg(feature = "in-host")]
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

/// The same native metadata drives both factory discovery and activation.
#[cfg(feature = "in-host")]
pub fn build_manifest() -> agistack_plugin_sdk::native::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(any(feature = "in-host", target_arch = "wasm32", test))]
mod policy;
