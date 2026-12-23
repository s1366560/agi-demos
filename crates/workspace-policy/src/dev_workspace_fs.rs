use std::path::{Component, Path, PathBuf};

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

const BLOCKED_HOME_SUBDIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".agistack-plugin-code-v1",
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
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    validate_workspace_root_with_env(canon, allowed_env.as_deref())
}

/// A saved or mounted path is already canonical. A later symlink must not
/// turn that grant into access to a different directory.
pub fn validate_mounted_root(root: &Path) -> Result<(), String> {
    if !root.is_absolute() || !root.is_dir() || !root.canonicalize().is_ok_and(|path| path == root)
    {
        return Err("mounted workspace root is unavailable or changed".into());
    }
    validate_workspace_root_allowed(root)
}

pub fn validate_not_blocked_root(canon: &Path) -> Result<(), String> {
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

pub fn validate_in_allowed_roots_env(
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

pub fn validate_workspace_root_with_env(
    canon: &Path,
    allowed_roots_env: Option<&str>,
) -> Result<(), String> {
    validate_not_blocked_root(canon)?;
    validate_in_allowed_roots_env(canon, allowed_roots_env)?;
    Ok(())
}

/// Validate session `workspace_root` metadata syntax and block sensitive system/credential roots.
///
/// Intentionally does NOT require `Path::is_dir()` at HTTP metadata create/update time so
/// synthetic test paths remain accepted until real tool execution validates directory existence.
pub fn validate_session_workspace_root_syntax(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("workspace_root cannot be empty".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c == '\0') {
        return Err("workspace_root contains invalid control characters".into());
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("workspace_root cannot contain '..' path traversal".into());
        }
    }
    if path.is_absolute() && path.parent().is_none() {
        return Err("workspace_root cannot be filesystem root '/'".into());
    }
    for blocked in BLOCKED_SYSTEM_ROOTS {
        let blocked_path = Path::new(blocked);
        if path == blocked_path || path.starts_with(blocked_path) {
            return Err(format!(
                "workspace_root '{trimmed}' points into blocked system directory '{blocked}'"
            ));
        }
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let first_seg = Path::new(rest)
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str());
        if let Some(seg) = first_seg {
            if BLOCKED_HOME_SUBDIRS.contains(&seg) {
                return Err(format!(
                    "workspace_root '{trimmed}' points into blocked sensitive directory '~/{seg}'"
                ));
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for sub in BLOCKED_HOME_SUBDIRS {
            let blocked_home = home.join(sub);
            if path == blocked_home || path.starts_with(&blocked_home) {
                return Err(format!(
                    "workspace_root '{trimmed}' points into blocked sensitive directory '~/{sub}'"
                ));
            }
        }
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_plugin_code_is_not_a_workspace() {
        assert!(
            validate_session_workspace_root_syntax("~/.agistack-plugin-code-v1/modules").is_err()
        );
        assert!(validate_session_workspace_root_syntax("~/.agistack-plugin-code-v1-user").is_ok());
        if let Some(home) = resolve_home_dir().and_then(|dir| dir.canonicalize().ok()) {
            assert!(validate_not_blocked_root(&home.join(".agistack-plugin-code-v1")).is_err());
        }
    }
}
