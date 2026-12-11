//! Safe directory listing, folder creation, workspace metadata detection,
//! and bounded text/code file preview helpers for `agistack.dev-workspace`.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agistack_api::contracts::{
    DirectoryEntryDto, DirectoryListResponse, FileContentResponse, WorkspaceMetadataDto,
};

const MAX_PREVIEW_BYTES_HARD: usize = 1024 * 1024;
const DEFAULT_PREVIEW_BYTES: usize = 256 * 1024;

const BLOCKED_SYSTEM_ROOTS: &[&str] = &[
    "/etc",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/root",
    "/sbin",
    "/usr/sbin",
    "/var/run",
];

pub fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// Validate that a browsed, created, or switched workspace root is not a sensitive
/// OS system directory (or filesystem root `/`), and satisfies `AGISTACK_ALLOWED_WORKSPACE_ROOTS`
/// when explicitly configured.
pub fn validate_workspace_root_allowed(canon: &Path) -> Result<(), String> {
    if canon.parent().is_none() {
        return Err("accessing or switching to filesystem root is not allowed".into());
    }
    let s = canon.to_string_lossy();
    for blocked in BLOCKED_SYSTEM_ROOTS {
        if s == *blocked || s.starts_with(&format!("{blocked}/")) {
            return Err(format!(
                "access to protected system directory '{blocked}' is denied"
            ));
        }
    }
    if let Ok(allowed_env) = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS") {
        let roots: Vec<PathBuf> = allowed_env
            .split(':')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .filter_map(|v| PathBuf::from(v).canonicalize().ok())
            .collect();
        if !roots.is_empty() && !roots.iter().any(|r| canon.starts_with(r)) {
            return Err("path is outside AGISTACK_ALLOWED_WORKSPACE_ROOTS".into());
        }
    }
    Ok(())
}

pub fn list_directory(
    requested_path: Option<&str>,
    fallback_root: &Path,
    show_hidden: bool,
) -> Result<DirectoryListResponse, String> {
    let target = match requested_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some("~") => resolve_home_dir().unwrap_or_else(|| fallback_root.to_path_buf()),
        Some(raw) if raw.starts_with("~/") => resolve_home_dir()
            .map(|h| h.join(&raw[2..]))
            .unwrap_or_else(|| PathBuf::from(raw)),
        Some(raw) => PathBuf::from(raw),
        None => fallback_root.to_path_buf(),
    };

    if !target.is_dir() {
        return Err(format!("directory does not exist: {}", target.display()));
    }
    let canon = target.canonicalize().unwrap_or(target);
    validate_workspace_root_allowed(&canon)?;
    let parent_path = canon
        .parent()
        .filter(|p| validate_workspace_root_allowed(p).is_ok())
        .map(|p| p.to_string_lossy().into_owned());
    let home_path = resolve_home_dir().map(|p| p.to_string_lossy().into_owned());

    let read_dir = fs::read_dir(&canon).map_err(|e| format!("failed to read directory: {e}"))?;
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if is_hidden && !show_hidden {
            continue;
        }
        let path = item.path();
        let meta = match item.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        entries.push(DirectoryEntryDto {
            name,
            path: path.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            is_hidden,
            size_bytes: if meta.is_file() { meta.len() } else { 0 },
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });

    let metadata = inspect_workspace_metadata(&canon);
    Ok(DirectoryListResponse {
        path: canon.to_string_lossy().into_owned(),
        parent_path,
        home_path,
        entries,
        metadata,
    })
}

pub fn create_directory(parent: &str, name: &str) -> Result<String, String> {
    let trimmed_parent = parent.trim();
    let trimmed_name = name.trim();
    if trimmed_parent.is_empty() || trimmed_name.is_empty() {
        return Err("parent and folder name are required".into());
    }
    if trimmed_name.contains('/')
        || trimmed_name.contains('\\')
        || trimmed_name == "."
        || trimmed_name == ".."
    {
        return Err("folder name must be a single valid path segment".into());
    }
    let parent_path = PathBuf::from(trimmed_parent);
    if !parent_path.is_dir() {
        return Err(format!("parent directory does not exist: {trimmed_parent}"));
    }
    let canon_parent = parent_path.canonicalize().unwrap_or(parent_path);
    validate_workspace_root_allowed(&canon_parent)?;
    let target = canon_parent.join(trimmed_name);
    fs::create_dir(&target).map_err(|e| format!("failed to create directory: {e}"))?;
    Ok(target.to_string_lossy().into_owned())
}

/// Assign deterministic unique display labels for workspace folders (basename,
/// or `name (parent)` when multiple folders share a basename).
pub fn workspace_folder_labels(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut base_counts = std::collections::HashMap::<String, usize>::new();
    let bases: Vec<String> = roots
        .iter()
        .map(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("workspace")
                .to_string()
        })
        .collect();
    for b in &bases {
        *base_counts.entry(b.clone()).or_insert(0) += 1;
    }

    let mut used = std::collections::HashSet::<String>::new();
    let mut out = Vec::with_capacity(roots.len());
    for (idx, (root, base)) in roots.iter().zip(bases).enumerate() {
        let mut label = if base_counts.get(&base).copied().unwrap_or(0) > 1 {
            if let Some(parent_name) = root
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
            {
                format!("{base} ({parent_name})")
            } else {
                format!("{base}-{}", idx + 1)
            }
        } else {
            base.clone()
        };
        if !used.insert(label.clone()) {
            let mut n = 2usize;
            while !used.insert(format!("{label}-{n}")) {
                n += 1;
            }
            label = format!("{label}-{n}");
        }
        out.push((label, root.clone()));
    }
    out
}

/// Read a text/code file strictly inside one of the mounted `workspace_roots`,
/// honoring an optional explicit `folder_root` selector and rejecting any
/// traversal or symlink escape outside all mounted folders.
pub fn read_workspace_file_content_in_roots(
    workspace_roots: &[PathBuf],
    relative_or_abs: &str,
    folder_root: Option<&str>,
    max_bytes: Option<usize>,
) -> Result<FileContentResponse, String> {
    let trimmed = relative_or_abs.trim();
    if trimmed.is_empty() {
        return Err("path is required".into());
    }
    let canon_roots: Vec<PathBuf> = workspace_roots
        .iter()
        .map(|r| r.canonicalize().unwrap_or_else(|_| r.clone()))
        .collect();
    if canon_roots.is_empty() {
        return Err("no workspace roots configured".into());
    }
    let labeled = workspace_folder_labels(&canon_roots);

    let (matched_label, matched_root, joined) = if let Some(explicit_folder) =
        folder_root.map(str::trim).filter(|s| !s.is_empty())
    {
        let explicit_canon = PathBuf::from(explicit_folder)
            .canonicalize()
            .map_err(|e| format!("invalid folder root: {e}"))?;
        let Some((lbl, root)) = labeled.iter().find(|(_, r)| r == &explicit_canon) else {
            return Err("requested folder is not mounted in active workspace".into());
        };
        let candidate = Path::new(trimmed);
        let target = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            for comp in candidate.components() {
                if matches!(comp, Component::ParentDir) {
                    return Err("path traversal outside workspace root is not allowed".into());
                }
            }
            // Strip leading `<folder_name>/` if caller passed a display path.
            let stripped = trimmed.strip_prefix(&format!("{lbl}/")).unwrap_or(trimmed);
            root.join(stripped)
        };
        (lbl.clone(), root.clone(), target)
    } else {
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            let Some((lbl, root)) = labeled
                .iter()
                .filter(|(_, r)| candidate.starts_with(r))
                .max_by_key(|(_, r)| r.as_os_str().len())
            else {
                return Err("path escapes active workspace root".into());
            };
            (lbl.clone(), root.clone(), candidate.to_path_buf())
        } else {
            for comp in candidate.components() {
                if matches!(comp, Component::ParentDir) {
                    return Err("path traversal outside workspace root is not allowed".into());
                }
            }
            let (primary_lbl, primary_root) = &labeled[0];
            let primary_joined = primary_root.join(candidate);
            if primary_joined.exists() || labeled.len() == 1 {
                (primary_lbl.clone(), primary_root.clone(), primary_joined)
            } else {
                let mut found = None;
                for (lbl, root) in &labeled {
                    if let Some(rest) = trimmed
                        .strip_prefix(lbl.as_str())
                        .and_then(|r| r.strip_prefix('/').or_else(|| r.strip_prefix('\\')))
                    {
                        found = Some((lbl.clone(), root.clone(), root.join(rest)));
                        break;
                    }
                }
                found.unwrap_or_else(|| (primary_lbl.clone(), primary_root.clone(), primary_joined))
            }
        }
    };

    let file_canon = joined
        .canonicalize()
        .map_err(|e| format!("file not found: {e}"))?;
    if !file_canon.starts_with(&matched_root) {
        return Err("path escapes active workspace root".into());
    }
    if !file_canon.is_file() {
        return Err("target path is not a regular file".into());
    }

    let limit = max_bytes
        .unwrap_or(DEFAULT_PREVIEW_BYTES)
        .clamp(1024, MAX_PREVIEW_BYTES_HARD);
    let meta = fs::metadata(&file_canon).map_err(|e| format!("failed to stat file: {e}"))?;
    let total_size = meta.len();
    let file = fs::File::open(&file_canon).map_err(|e| format!("failed to open file: {e}"))?;
    let mut bytes = Vec::with_capacity((total_size as usize).min(limit + 1));
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed to read file: {e}"))?;

    let sample_len = bytes.len().min(8192);
    let is_binary = bytes[..sample_len].contains(&0);

    let rel_path = file_canon
        .strip_prefix(&matched_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file_canon.to_string_lossy().into_owned());
    let language = detect_language(&rel_path);
    let folder_root_str = matched_root.to_string_lossy().into_owned();

    if is_binary {
        return Ok(FileContentResponse {
            path: rel_path,
            language,
            content: String::new(),
            line_count: 0,
            size_bytes: total_size,
            truncated: false,
            is_binary: true,
            folder_name: Some(matched_label),
            folder_root: Some(folder_root_str),
        });
    }

    let truncated = bytes.len() > limit || total_size > limit as u64;
    let slice = if bytes.len() > limit {
        &bytes[..limit]
    } else {
        &bytes[..]
    };
    let content = String::from_utf8_lossy(slice).into_owned();
    let line_count = if content.is_empty() {
        0
    } else {
        content.lines().count()
    };

    Ok(FileContentResponse {
        path: rel_path,
        language,
        content,
        line_count,
        size_bytes: total_size,
        truncated,
        is_binary: false,
        folder_name: Some(matched_label),
        folder_root: Some(folder_root_str),
    })
}

pub fn inspect_workspace_metadata(dir: &Path) -> WorkspaceMetadataDto {
    let git_branch = read_git_branch(dir);
    let mut skills_count = 0usize;
    let skills_dir = dir.join(".agents").join("skills");
    if let Ok(rd) = fs::read_dir(&skills_dir) {
        for entry in rd.flatten() {
            if entry.path().join("SKILL.md").is_file() {
                skills_count += 1;
            }
        }
    }

    let mut rules_count = 0usize;
    for rule_name in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
        if dir.join(rule_name).is_file() {
            rules_count += 1;
        }
    }
    if let Ok(rd) = fs::read_dir(dir.join(".agistack").join("rules")) {
        rules_count += rd
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
            .count();
    }

    let mut detected_languages = Vec::new();
    for (marker, lang) in [
        ("Cargo.toml", "Rust"),
        ("package.json", "TypeScript"),
        ("pyproject.toml", "Python"),
        ("go.mod", "Go"),
    ] {
        if dir.join(marker).exists() {
            detected_languages.push(lang.to_string());
        }
    }

    WorkspaceMetadataDto {
        git_branch,
        skills_count,
        rules_count,
        detected_languages,
    }
}

pub fn read_git_branch(dir: &Path) -> Option<String> {
    let dot_git = dir.join(".git");
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let gitdir = raw.trim().strip_prefix("gitdir:")?.trim();
        let resolved = Path::new(gitdir);
        if resolved.is_absolute() {
            resolved.join("HEAD")
        } else {
            dir.join(resolved).join("HEAD")
        }
    } else {
        return None;
    };
    let head = fs::read_to_string(head_path).ok()?;
    let trimmed = head.trim();
    if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
        Some(branch.to_string())
    } else if trimmed.len() >= 7 {
        Some(trimmed[..7].to_string())
    } else {
        None
    }
}

fn detect_language(path: &str) -> String {
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "go" => "go",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" => "markdown",
        "css" => "css",
        "html" | "htm" => "html",
        "sql" => "sql",
        "sh" | "bash" | "zsh" => "shell",
        _ => "text",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(prefix: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("agistack-{prefix}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn read_workspace_file_rejects_traversal_and_reads_valid_file() {
        let dir = TempTestDir::new("ws-read");
        let file = dir.path().join("hello.rs");
        fs::write(&file, "fn main() {}\n").unwrap();

        let roots = vec![dir.path().to_path_buf()];
        let ok = read_workspace_file_content_in_roots(&roots, "hello.rs", None, None).unwrap();
        assert_eq!(ok.language, "rust");
        assert_eq!(ok.line_count, 1);
        assert!(!ok.is_binary);

        let err =
            read_workspace_file_content_in_roots(&roots, "../etc/passwd", None, None).unwrap_err();
        assert!(err.contains("traversal") || err.contains("escapes"));
    }

    #[test]
    fn list_directory_filters_hidden_and_creates_safe_subdir() {
        let dir = TempTestDir::new("ws-list");
        fs::create_dir(dir.path().join(".secret")).unwrap();
        fs::create_dir(dir.path().join("visible")).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\nname='x'\n").unwrap();

        let no_hidden =
            list_directory(Some(dir.path().to_str().unwrap()), dir.path(), false).unwrap();
        assert!(no_hidden.entries.iter().all(|e| !e.is_hidden));
        assert!(no_hidden
            .metadata
            .detected_languages
            .contains(&"Rust".to_string()));

        let with_hidden =
            list_directory(Some(dir.path().to_str().unwrap()), dir.path(), true).unwrap();
        assert!(with_hidden.entries.iter().any(|e| e.name == ".secret"));

        assert!(create_directory(dir.path().to_str().unwrap(), "../escape").is_err());
        let created = create_directory(dir.path().to_str().unwrap(), "sub").unwrap();
        assert!(Path::new(&created).is_dir());
    }

    #[test]
    fn read_workspace_file_in_roots_supports_explicit_folder_prefix_and_blocks_escape() {
        let root_a = TempTestDir::new("ws-multi-a");
        let root_b = TempTestDir::new("ws-multi-b");
        let outside = TempTestDir::new("ws-outside");

        fs::write(root_a.path().join("README.md"), "# Folder A\n").unwrap();
        fs::write(root_b.path().join("README.md"), "# Folder B\n").unwrap();
        fs::write(outside.path().join("secret.txt"), "nope\n").unwrap();

        let roots = vec![root_a.path().to_path_buf(), root_b.path().to_path_buf()];

        // Default relative resolves against primary (root_a)
        let a_res = read_workspace_file_content_in_roots(&roots, "README.md", None, None).unwrap();
        assert!(a_res.content.contains("Folder A"));

        // Explicit folder_root resolves same relative path in root_b
        let b_res = read_workspace_file_content_in_roots(
            &roots,
            "README.md",
            Some(root_b.path().to_str().unwrap()),
            None,
        )
        .unwrap();
        assert!(b_res.content.contains("Folder B"));
        assert_eq!(
            b_res.folder_name.as_deref(),
            root_b.path().file_name().and_then(|s| s.to_str())
        );

        // Labeled prefix `<folder_b>/README.md` resolves root_b
        let b_name = root_b.path().file_name().unwrap().to_string_lossy();
        let prefix_res = read_workspace_file_content_in_roots(
            &roots,
            &format!("{b_name}/README.md"),
            None,
            None,
        )
        .unwrap();
        assert!(prefix_res.content.contains("Folder B"));

        // Unmounted folder_root and outside absolute path are rejected
        assert!(read_workspace_file_content_in_roots(
            &roots,
            "secret.txt",
            Some(outside.path().to_str().unwrap()),
            None
        )
        .is_err());
        assert!(read_workspace_file_content_in_roots(
            &roots,
            outside.path().join("secret.txt").to_str().unwrap(),
            None,
            None
        )
        .is_err());
    }
}
