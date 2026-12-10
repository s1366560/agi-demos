//! Workspace Project Rules discovery (`AGENTS.md`, `CLAUDE.md`, `.agistack/rules/*.md`)
//! with canonical-path symlink deduplication and fast bounded workspace file listing
//! for `@file` composer autocomplete.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

const MAX_RULE_BYTES: usize = 32 * 1024;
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
pub struct ProjectRuleEntry {
    pub name: String,
    pub path: String,
    pub byte_len: usize,
}

#[derive(Debug, Clone)]
struct LoadedRule {
    meta: ProjectRuleEntry,
    content: String,
}

#[derive(Clone, Default)]
pub struct ProjectRulesCatalog {
    workspace_root: Arc<RwLock<Option<PathBuf>>>,
    plugin_dirs: Arc<RwLock<std::collections::BTreeMap<String, PathBuf>>>,
    rules: Arc<RwLock<Vec<LoadedRule>>>,
}

impl ProjectRulesCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Discover `AGENTS.md`, `CLAUDE.md` (deduplicated via canonical path so
    /// symlinks like `CLAUDE.md -> AGENTS.md` are never loaded twice), and
    /// `.agistack/rules/*.md` in `workspace_root`.
    pub fn discover(workspace_root: &Path) -> Self {
        let catalog = Self {
            workspace_root: Arc::new(RwLock::new(Some(workspace_root.to_path_buf()))),
            plugin_dirs: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
            rules: Arc::new(RwLock::new(Vec::new())),
        };
        catalog.reload();
        catalog
    }

    pub fn set_workspace_root(&self, workspace_root: &Path) -> usize {
        if let Ok(mut guard) = self.workspace_root.write() {
            *guard = Some(workspace_root.to_path_buf());
        }
        self.reload()
    }

    /// Hot-mount a plugin's markdown rules directory.
    pub fn register_plugin_dir(&self, plugin_id: &str, dir: PathBuf) -> usize {
        if let Ok(mut guard) = self.plugin_dirs.write() {
            guard.insert(plugin_id.to_string(), dir);
        }
        self.reload()
    }

    /// Hot-unmount a plugin's markdown rules directory.
    pub fn unregister_plugin_dir(&self, plugin_id: &str) -> usize {
        if let Ok(mut guard) = self.plugin_dirs.write() {
            guard.remove(plugin_id);
        }
        self.reload()
    }

    pub fn reload(&self) -> usize {
        let root_opt = self.workspace_root.read().ok().and_then(|g| g.clone());
        let plugin_dirs = self
            .plugin_dirs
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut seen_canon = BTreeSet::<PathBuf>::new();
        let mut loaded = Vec::<LoadedRule>::new();

        if let Some(root) = root_opt.as_deref() {
            for rel in ["AGENTS.md", "CLAUDE.md"] {
                try_load_rule(root, &root.join(rel), rel, &mut seen_canon, &mut loaded);
            }

            let rules_dir = root.join(".agistack").join("rules");
            if let Ok(entries) = std::fs::read_dir(&rules_dir) {
                let mut paths: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|s| s.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    })
                    .collect();
                paths.sort();
                for p in paths {
                    let rel = p
                        .strip_prefix(root)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .replace('\\', "/");
                    try_load_rule(root, &p, &rel, &mut seen_canon, &mut loaded);
                }
            }
        }

        for (plugin_id, dir) in plugin_dirs {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let mut paths: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_file()
                            && p.extension()
                                .and_then(|s| s.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    })
                    .collect();
                paths.sort();
                for p in paths {
                    let file_name = p.file_name().and_then(|s| s.to_str()).unwrap_or("rule.md");
                    let rel = format!("plugin:{plugin_id}/{file_name}");
                    try_load_rule(&dir, &p, &rel, &mut seen_canon, &mut loaded);
                }
            }
        }

        let count = loaded.len();
        if let Ok(mut guard) = self.rules.write() {
            *guard = loaded;
        }
        count
    }

    pub fn list(&self) -> Vec<ProjectRuleEntry> {
        self.rules
            .read()
            .map(|g| g.iter().map(|r| r.meta.clone()).collect())
            .unwrap_or_default()
    }

    /// Render discovered project rules as a static block appended ONCE to
    /// `seq 0` `SystemMessage` so KV-cache prefix stays 100% immutable.
    pub fn render_static_section(&self) -> Option<String> {
        let guard = self.rules.read().ok()?;
        if guard.is_empty() {
            return None;
        }
        let mut out = String::from("\n\n# Workspace Project Rules\n");
        for rule in guard.iter() {
            out.push_str(&format!(
                "\n## {}\n{}\n",
                rule.meta.path,
                rule.content.trim()
            ));
        }
        Some(out)
    }
}

fn try_load_rule(
    _root: &Path,
    path: &Path,
    rel_label: &str,
    seen_canon: &mut BTreeSet<PathBuf>,
    out: &mut Vec<LoadedRule>,
) {
    if !path.is_file() {
        return;
    }
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !seen_canon.insert(canon) {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut end = trimmed.len().min(MAX_RULE_BYTES);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let content = trimmed[..end].to_string();
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_label)
        .to_string();
    out.push(LoadedRule {
        meta: ProjectRuleEntry {
            name,
            path: rel_label.to_string(),
            byte_len: content.len(),
        },
        content,
    });
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileEntry {
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// Fast bounded workspace file search for `@file` composer autocomplete.
pub fn list_workspace_files(root: &Path, query: &str, limit: usize) -> Vec<WorkspaceFileEntry> {
    let q = query.trim().to_ascii_lowercase();
    let cap = limit.clamp(1, 200);
    let mut out = Vec::new();
    walk_workspace(root, root, &q, cap, 0, &mut out);
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.truncate(cap);
    out
}

fn walk_workspace(
    root: &Path,
    dir: &Path,
    query_lower: &str,
    cap: usize,
    depth: usize,
    out: &mut Vec<WorkspaceFileEntry>,
) {
    if depth > 7 || out.len() >= cap * 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        if let Ok(rel) = path.strip_prefix(root) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !is_dir
                && (query_lower.is_empty() || rel_str.to_ascii_lowercase().contains(query_lower))
            {
                out.push(WorkspaceFileEntry {
                    path: rel_str,
                    is_dir: false,
                    size_bytes: meta.len(),
                });
            }
        }
        if is_dir {
            walk_workspace(root, &path, query_lower, cap, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_agents_md_dedups_symlink_and_lists_workspace_files() {
        let tmp = std::env::temp_dir().join(format!("agistack-rules-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(tmp.join(".agistack/rules")).unwrap();
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("AGENTS.md"), "# Core Rule\nAlways run tests.").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.join("AGENTS.md"), tmp.join("CLAUDE.md")).unwrap();
        std::fs::write(tmp.join(".agistack/rules/rust.md"), "No clippy warnings.").unwrap();
        std::fs::write(tmp.join("src/main.rs"), "fn main() {}").unwrap();

        let catalog = ProjectRulesCatalog::discover(&tmp);
        let list = catalog.list();
        // CLAUDE.md -> AGENTS.md symlink MUST NOT be duplicated!
        assert_eq!(list.len(), 2);
        let rendered = catalog.render_static_section().unwrap();
        assert!(rendered.contains("Always run tests."));
        assert!(rendered.contains("No clippy warnings."));

        let files = list_workspace_files(&tmp, "main.rs", 20);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/main.rs");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
