//! Bounded workspace file search for the desktop composer.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".agistack-data",
    ".venv",
    "dist",
    "build",
    "__pycache__",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileEntry {
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_root: Option<String>,
}

/// Fast bounded workspace file search for `@file` composer autocomplete.
pub fn list_workspace_files(root: &Path, query: &str, limit: usize) -> Vec<WorkspaceFileEntry> {
    let label = root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_string();
    list_workspace_files_multi(&[(label, root.to_path_buf())], query, limit)
}

/// Fast bounded multi-folder workspace file search for `@file` autocomplete and Files explorer filter.
pub fn list_workspace_files_multi(
    roots: &[(String, PathBuf)],
    query: &str,
    limit: usize,
) -> Vec<WorkspaceFileEntry> {
    let q = query.trim().to_ascii_lowercase();
    let cap = limit.clamp(1, 200);
    let mut out = Vec::new();
    for (label, root) in roots {
        WorkspaceSearch {
            root,
            label,
            query: &q,
            cap,
        }
        .walk(root, 0, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.truncate(cap);
    out
}

struct WorkspaceSearch<'a> {
    root: &'a Path,
    label: &'a str,
    query: &'a str,
    cap: usize,
}

impl WorkspaceSearch<'_> {
    fn walk(&self, dir: &Path, depth: usize, out: &mut Vec<WorkspaceFileEntry>) {
        if depth > 7 || out.len() >= self.cap * 3 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= self.cap * 3 {
                break;
            }
            if SKIP_DIRS.contains(&entry.file_name().to_string_lossy().as_ref()) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                self.walk(&path, depth + 1, out);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(self.root) else {
                continue;
            };
            let relative = rel.to_string_lossy().replace('\\', "/");
            // Search by the display label too, but never make it part of the
            // path that the client sends back to the filesystem.
            if self.query.is_empty()
                || format!("{}/{relative}", self.label)
                    .to_ascii_lowercase()
                    .contains(self.query)
            {
                out.push(WorkspaceFileEntry {
                    path: relative,
                    is_dir: false,
                    size_bytes: meta.len(),
                    folder_name: Some(self.label.into()),
                    folder_root: Some(self.root.to_string_lossy().into_owned()),
                });
            }
        }
    }
}
