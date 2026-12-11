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
    workspace_root: &Path,
    requested_cwd: Option<&str>,
) -> Result<PathBuf, (u16, String)> {
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    resolve_and_validate_terminal_cwd_with_env(
        workspace_root,
        requested_cwd,
        allowed_env.as_deref(),
    )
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
    let canon_parent = parent_path
        .canonicalize()
        .map_err(|e| format!("failed to resolve parent directory: {e}"))?;
    validate_workspace_root_allowed(&canon_parent)?;
    let target = canon_parent.join(trimmed_name);
    validate_workspace_root_allowed(&target)?;
    fs::create_dir(&target).map_err(|e| format!("failed to create directory: {e}"))?;
    Ok(target.to_string_lossy().into_owned())
}

/// Read a text/code file strictly inside `workspace_root`, rejecting any
/// directory traversal or symlink escape outside the active workspace, and
/// capping memory allocation to `limit + 1` bytes.
pub fn read_workspace_file_content(
    workspace_root: &Path,
    relative_or_abs: &str,
    max_bytes: Option<usize>,
) -> Result<FileContentResponse, String> {
    let trimmed = relative_or_abs.trim();
    if trimmed.is_empty() {
        return Err("path is required".into());
    }
    let root_canon = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let candidate = Path::new(trimmed);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        for comp in candidate.components() {
            if matches!(comp, Component::ParentDir) {
                return Err("path traversal outside workspace root is not allowed".into());
            }
        }
        root_canon.join(candidate)
    };
    let file_canon = joined
        .canonicalize()
        .map_err(|e| format!("file not found: {e}"))?;
    if !file_canon.starts_with(&root_canon) {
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
        .strip_prefix(&root_canon)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file_canon.to_string_lossy().into_owned());
    let language = detect_language(&rel_path);

    if is_binary {
        return Ok(FileContentResponse {
            path: rel_path,
            language,
            content: String::new(),
            line_count: 0,
            size_bytes: total_size,
            truncated: false,
            is_binary: true,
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

fn read_git_branch(dir: &Path) -> Option<String> {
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

        let ok = read_workspace_file_content(dir.path(), "hello.rs", None).unwrap();
        assert_eq!(ok.language, "rust");
        assert_eq!(ok.line_count, 1);
        assert!(!ok.is_binary);

        let err = read_workspace_file_content(dir.path(), "../etc/passwd", None).unwrap_err();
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
    fn validate_workspace_root_blocks_system_roots_and_fail_closed_allowlist() {
        for blocked in ["/", "/etc", "/etc/ssh", "/proc", "/run", "/var/run"] {
            assert!(
                validate_workspace_root_with_env(Path::new(blocked), None).is_err(),
                "expected blocked root {blocked}"
            );
        }

        let parent = TempTestDir::new("ws-allowlist");
        let dir_a = parent.path().join("alpha");
        let dir_a_sub = dir_a.join("sub");
        let dir_a_evil = parent.path().join("alpha_evil");
        let dir_b = parent.path().join("beta");
        fs::create_dir_all(&dir_a_sub).unwrap();
        fs::create_dir_all(&dir_a_evil).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let dir_a_canon = dir_a.canonicalize().unwrap();
        let dir_a_sub_canon = dir_a_sub.canonicalize().unwrap();
        let dir_a_evil_canon = dir_a_evil.canonicalize().unwrap();
        let dir_b_canon = dir_b.canonicalize().unwrap();

        // Fail-closed: non-empty env pointing only to nonexistent directories must reject!
        assert!(validate_workspace_root_with_env(
            &dir_a_canon,
            Some("/nonexistent/agistack/allowlist/root")
        )
        .is_err());

        let allow = dir_a_canon.to_string_lossy().into_owned();
        assert!(validate_workspace_root_with_env(&dir_a_canon, Some(&allow)).is_ok());
        assert!(validate_workspace_root_with_env(&dir_a_sub_canon, Some(&allow)).is_ok());
        assert!(validate_workspace_root_with_env(&dir_a_evil_canon, Some(&allow)).is_err());
        assert!(validate_workspace_root_with_env(&dir_b_canon, Some(&allow)).is_err());

        // Fail-closed: colon-only, whitespace-only, or nonexistent allowlist values MUST reject.
        assert!(validate_workspace_root_with_env(&dir_a_canon, Some(":::")).is_err());
        assert!(validate_workspace_root_with_env(&dir_a_canon, Some(" : : ")).is_err());
        assert!(validate_workspace_root_with_env(&dir_a_canon, Some("   ")).is_err());
        assert!(validate_workspace_root_with_env(&dir_a_canon, Some("\t\n")).is_err());

        // Unset (None) or empty string ("") falls back to blocklist only.
        assert!(validate_workspace_root_with_env(&dir_b_canon, None).is_ok());
        assert!(validate_workspace_root_with_env(&dir_b_canon, Some("")).is_ok());
    }

    #[test]
    fn resolve_and_validate_terminal_cwd_enforces_containment_symlinks_and_dirs() {
        let parent = TempTestDir::new("term-cwd");
        let ws = parent.path().join("workspace");
        let sub = ws.join("sub");
        let outside = parent.path().join("outside");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws.join("file.txt"), "hello").unwrap();

        let ws_canon = ws.canonicalize().unwrap();
        let sub_canon = sub.canonicalize().unwrap();

        assert_eq!(
            resolve_and_validate_terminal_cwd_with_env(&ws, None, None).unwrap(),
            ws_canon
        );
        assert_eq!(
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("   "), None).unwrap(),
            ws_canon
        );
        assert_eq!(
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("sub"), None).unwrap(),
            sub_canon
        );

        let err_traversal =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("../outside"), None).unwrap_err();
        assert_eq!(err_traversal.0, 403);

        for sys in ["/etc", "/"] {
            let err_sys =
                resolve_and_validate_terminal_cwd_with_env(&ws, Some(sys), None).unwrap_err();
            assert_eq!(err_sys.0, 403, "expected 403 for {sys}");
        }

        // File inside a blocked system root returns 403 (not 400) when present.
        if Path::new("/etc/passwd").exists() {
            let err_etc_file =
                resolve_and_validate_terminal_cwd_with_env(&ws, Some("/etc/passwd"), None)
                    .unwrap_err();
            assert_eq!(err_etc_file.0, 403);
        }

        // Colon-only and whitespace-only allowlists fail closed with 403 even for default cwd.
        let err_colons =
            resolve_and_validate_terminal_cwd_with_env(&ws, None, Some(":::")).unwrap_err();
        assert_eq!(err_colons.0, 403);
        let err_spaces =
            resolve_and_validate_terminal_cwd_with_env(&ws, None, Some("   ")).unwrap_err();
        assert_eq!(err_spaces.0, 403);

        let err_missing =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("does-not-exist"), None)
                .unwrap_err();
        assert_eq!(err_missing.0, 400);

        let err_file =
            resolve_and_validate_terminal_cwd_with_env(&ws, Some("file.txt"), None).unwrap_err();
        assert_eq!(err_file.0, 400);

        if resolve_home_dir().is_some() {
            let err_home =
                resolve_and_validate_terminal_cwd_with_env(&ws, Some("~"), None).unwrap_err();
            assert_eq!(err_home.0, 403);
        }

        // Workspace root itself outside configured allowlist -> 403 even for cwd: None.
        let outside_allow = outside
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let err_allow = resolve_and_validate_terminal_cwd_with_env(&ws, None, Some(&outside_allow))
            .unwrap_err();
        assert_eq!(err_allow.0, 403);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_etc = ws.join("link_etc");
            symlink("/etc", &link_etc).unwrap();
            let err_etc = resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_etc"), None)
                .unwrap_err();
            assert_eq!(err_etc.0, 403);

            let link_out = ws.join("link_out");
            symlink(&outside, &link_out).unwrap();
            let err_out = resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_out"), None)
                .unwrap_err();
            assert_eq!(err_out.0, 403);

            let link_in = ws.join("link_sub");
            symlink(&sub, &link_in).unwrap();
            assert_eq!(
                resolve_and_validate_terminal_cwd_with_env(&ws, Some("link_sub"), None).unwrap(),
                sub_canon
            );
        }
    }
}
