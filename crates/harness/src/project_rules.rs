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
    workspace_roots: Arc<RwLock<Vec<PathBuf>>>,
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
            workspace_roots: Arc::new(RwLock::new(vec![workspace_root.to_path_buf()])),
            plugin_dirs: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
            rules: Arc::new(RwLock::new(Vec::new())),
        };
        catalog.reload();
        catalog
    }

    pub fn set_workspace_root(&self, workspace_root: &Path) -> usize {
        self.set_workspace_roots(&[workspace_root.to_path_buf()])
    }

    pub fn set_workspace_roots(&self, workspace_roots: &[PathBuf]) -> usize {
        let mut deduped = Vec::new();
        for root in workspace_roots {
            if !deduped.contains(root) {
                deduped.push(root.clone());
            }
        }
        if let Ok(mut guard) = self.workspace_roots.write() {
            *guard = deduped;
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
        let roots = self
            .workspace_roots
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let plugin_dirs = self
            .plugin_dirs
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut seen_canon = BTreeSet::<PathBuf>::new();
        let mut loaded = Vec::<LoadedRule>::new();
        let multi = roots.len() > 1;

        for (idx, root) in roots.iter().enumerate() {
            let folder_label = root
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace");
            let label_for = |rel: &str| -> String {
                if multi && idx > 0 {
                    format!("{folder_label}/{rel}")
                } else {
                    rel.to_string()
                }
            };

            for rel in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
                let lbl = label_for(rel);
                try_load_rule(root, &root.join(rel), &lbl, &mut seen_canon, &mut loaded);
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
                    let lbl = label_for(&rel);
                    try_load_rule(root, &p, &lbl, &mut seen_canon, &mut loaded);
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
    let multi = roots.len() > 1;
    let mut out = Vec::new();
    for (idx, (label, root)) in roots.iter().enumerate() {
        let root_str = root.to_string_lossy().into_owned();
        let prefix = if multi && idx > 0 {
            Some(label.as_str())
        } else {
            None
        };
        walk_workspace(root, root, &q, cap, 0, prefix, label, &root_str, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.truncate(cap);
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_workspace(
    root: &Path,
    dir: &Path,
    query_lower: &str,
    cap: usize,
    depth: usize,
    path_prefix: Option<&str>,
    folder_name: &str,
    folder_root: &str,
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
            let display_path = match path_prefix {
                Some(prefix) => format!("{prefix}/{rel_str}"),
                None => rel_str.clone(),
            };
            let matches_query = query_lower.is_empty()
                || display_path.to_ascii_lowercase().contains(query_lower)
                || folder_name.to_ascii_lowercase().contains(query_lower);
            if !is_dir && matches_query {
                out.push(WorkspaceFileEntry {
                    path: display_path,
                    is_dir: false,
                    size_bytes: meta.len(),
                    folder_name: Some(folder_name.to_string()),
                    folder_root: Some(folder_root.to_string()),
                });
            }
        }
        if is_dir {
            walk_workspace(
                root,
                &path,
                query_lower,
                cap,
                depth + 1,
                path_prefix,
                folder_name,
                folder_root,
                out,
            );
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

    #[test]
    fn multi_folder_rules_and_files_span_multiple_roots() {
        let base =
            std::env::temp_dir().join(format!("agistack-rules-multi-{}", uuid::Uuid::new_v4()));
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        std::fs::create_dir_all(repo_a.join("src")).unwrap();
        std::fs::create_dir_all(repo_b.join("pkg")).unwrap();
        std::fs::write(repo_a.join("AGENTS.md"), "Rule from A").unwrap();
        std::fs::write(repo_b.join("AGENTS.md"), "Rule from B").unwrap();
        std::fs::write(repo_a.join("src/a.rs"), "pub fn a() {}").unwrap();
        std::fs::write(repo_b.join("pkg/b.ts"), "export const b = 1;").unwrap();

        let catalog = ProjectRulesCatalog::discover(&repo_a);
        catalog.set_workspace_roots(&[repo_a.clone(), repo_b.clone()]);
        let rendered = catalog.render_static_section().unwrap();
        assert!(rendered.contains("Rule from A"));
        assert!(rendered.contains("Rule from B"));

        let files = list_workspace_files_multi(
            &[
                ("repo-a".to_string(), repo_a.clone()),
                ("repo-b".to_string(), repo_b.clone()),
            ],
            "",
            50,
        );
        assert!(files
            .iter()
            .any(|f| f.path == "src/a.rs" && f.folder_name.as_deref() == Some("repo-a")));
        assert!(files
            .iter()
            .any(|f| f.path == "repo-b/pkg/b.ts" && f.folder_name.as_deref() == Some("repo-b")));

        let _ = std::fs::remove_dir_all(&base);
    }
}
