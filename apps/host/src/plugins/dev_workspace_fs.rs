//! Safe directory listing, folder creation, workspace metadata detection,
//! and bounded text/code file preview helpers for `agistack.dev-workspace`.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agistack_contracts::{
    DirectoryEntryDto, DirectoryListResponse, FileContentResponse, WorkspaceMetadataDto,
};

const MAX_PREVIEW_BYTES_HARD: usize = 1024 * 1024;
const DEFAULT_PREVIEW_BYTES: usize = 256 * 1024;

const BLOCKED_SYSTEM_ROOTS: &[&str] = &[
    "/etc",
    "/private/etc",
    "/proc",
    "/sys",
    "/dev",
    "/boot",
    "/root",
    "/run",
    "/sbin",
    "/usr/sbin",
    "/var/run",
    "/private/var/run",
];

const BLOCKED_HOME_SUBDIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".kube"];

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
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    validate_workspace_root_with_env(canon, allowed_env.as_deref())
}

/// A saved or mounted path is already canonical. A later symlink must not
/// turn that grant into access to a different directory.
pub(super) fn validate_mounted_root(root: &Path) -> Result<(), String> {
    if !root.is_absolute() || !root.is_dir() || !root.canonicalize().is_ok_and(|path| path == root)
    {
        return Err("mounted workspace root is unavailable or changed".into());
    }
    validate_workspace_root_allowed(root)
}

pub(crate) fn validate_not_blocked_root(canon: &Path) -> Result<(), String> {
    if canon.parent().is_none() {
        return Err("accessing or switching to filesystem root is not allowed".into());
    }
    for blocked in BLOCKED_SYSTEM_ROOTS {
        if canon.starts_with(Path::new(blocked)) {
            return Err(format!(
                "access to protected system directory '{blocked}' is denied"
            ));
        }
    }
    if let Some(home) = resolve_home_dir().and_then(|h| h.canonicalize().ok()) {
        for subdir in BLOCKED_HOME_SUBDIRS {
            if canon.starts_with(home.join(subdir)) {
                return Err(format!(
                    "access to sensitive home directory '~/{subdir}' is denied"
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_in_allowed_roots_env(
    canon: &Path,
    allowed_roots_env: Option<&str>,
) -> Result<(), String> {
    if let Some(allowed_env) = allowed_roots_env.filter(|s| !s.is_empty()) {
        let configured: Vec<&str> = allowed_env
            .split(':')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect();
        let roots: Vec<PathBuf> = configured
            .iter()
            .filter_map(|v| PathBuf::from(v).canonicalize().ok())
            .collect();
        if configured.is_empty() || roots.is_empty() || !roots.iter().any(|r| canon.starts_with(r))
        {
            return Err("path is outside AGISTACK_ALLOWED_WORKSPACE_ROOTS".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_workspace_root_with_env(
    canon: &Path,
    allowed_roots_env: Option<&str>,
) -> Result<(), String> {
    validate_not_blocked_root(canon)?;
    validate_in_allowed_roots_env(canon, allowed_roots_env)?;
    Ok(())
}

/// Resolve and validate a terminal `cwd` against canonicalization, directory-ness,
/// `validate_workspace_root_allowed`, and strict containment inside `workspace_root`.
pub fn resolve_and_validate_terminal_cwd(
    workspace_roots: &[PathBuf],
    requested_cwd: Option<&str>,
) -> Result<PathBuf, (u16, String)> {
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    let Some(primary) = workspace_roots.first() else {
        return Err((403, "no authorized workspace root".into()));
    };
    let selected = requested_cwd
        .map(str::trim)
        .map(Path::new)
        .filter(|cwd| cwd.is_absolute())
        .and_then(|cwd| cwd.canonicalize().ok())
        .and_then(|cwd| workspace_roots.iter().find(|root| cwd.starts_with(root)))
        .unwrap_or(primary);
    validate_mounted_root(selected).map_err(|msg| (403, msg))?;
    resolve_and_validate_terminal_cwd_with_env(selected, requested_cwd, allowed_env.as_deref())
}

pub(crate) fn resolve_and_validate_terminal_cwd_with_env(
    workspace_root: &Path,
    requested_cwd: Option<&str>,
    allowed_roots_env: Option<&str>,
) -> Result<PathBuf, (u16, String)> {
    let root_canon = workspace_root
        .canonicalize()
        .map_err(|e| (400, format!("invalid active workspace root: {e}")))?;

    let candidate = match requested_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        None => root_canon.clone(),
        Some("~") => resolve_home_dir()
            .ok_or_else(|| (400, "unable to resolve home directory for '~'".to_string()))?,
        Some(raw) if raw.starts_with("~/") => resolve_home_dir()
            .map(|h| h.join(&raw[2..]))
            .ok_or_else(|| (400, "unable to resolve home directory for '~/'".to_string()))?,
        Some(raw) if Path::new(raw).is_absolute() => PathBuf::from(raw),
        Some(raw) => root_canon.join(raw),
    };

    let canon = candidate
        .canonicalize()
        .map_err(|e| (400, format!("terminal cwd does not exist: {e}")))?;

    validate_workspace_root_with_env(&canon, allowed_roots_env).map_err(|err| (403, err))?;

    if !canon.starts_with(&root_canon) {
        return Err((
            403,
            format!(
                "terminal cwd '{}' escapes active workspace root",
                canon.display()
            ),
        ));
    }

    if !canon.is_dir() {
        return Err((
            400,
            format!("terminal cwd is not a directory: {}", canon.display()),
        ));
    }

    Ok(canon)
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
    let canon = target
        .canonicalize()
        .map_err(|e| format!("failed to resolve directory: {e}"))?;
    validate_workspace_root_allowed(&canon)?;
    let parent_path = canon
        .parent()
        .filter(|p| validate_workspace_root_allowed(p).is_ok())
        .map(|p| p.to_string_lossy().into_owned());
    let home_path = resolve_home_dir()
        .and_then(|home| home.canonicalize().ok())
        .filter(|home| validate_workspace_root_allowed(home).is_ok())
        .map(|home| home.to_string_lossy().into_owned());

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
    let canon_parent = parent_path
        .canonicalize()
        .map_err(|e| format!("failed to resolve parent directory: {e}"))?;
    validate_workspace_root_allowed(&canon_parent)?;
    let target = canon_parent.join(trimmed_name);
    validate_workspace_root_allowed(&target)?;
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
    if workspace_roots.is_empty() {
        return Err("no workspace roots configured".into());
    }
    for root in workspace_roots {
        validate_mounted_root(root)?;
    }
    let labeled = workspace_folder_labels(workspace_roots);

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
    validate_workspace_root_allowed(&file_canon)?;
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
    validate_mounted_root(dir).ok()?;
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
#[path = "dev_workspace_fs_tests.rs"]
mod tests;
