//! Single source of truth for session `workspace_root` authorization across:
//! - HTTP session create/update routes (`POST /sessions`, `PUT /sessions/{id}/meta`),
//! - `FsObservationPolicy` pre-dispatch defense-in-depth (`WorkspaceAuthValidator`), and
//! - `WorkspaceToolsPlugin` per-call execution validation.

use std::fs;
use std::path::{Path, PathBuf};

use super::dev_workspace_fs::{
    resolve_home_dir, validate_in_allowed_roots_env, validate_not_blocked_root,
    validate_workspace_root_with_env,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAuthError {
    /// Target path does not exist, cannot be canonicalized, or is not a directory.
    InvalidPath(String),
    /// Target path violates blocked system/home roots, `AGISTACK_ALLOWED_WORKSPACE_ROOTS`,
    /// or Cloud tenant default-workspace containment.
    PermissionDenied(String),
}

impl std::fmt::Display for WorkspaceAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath(msg) | Self::PermissionDenied(msg) => f.write_str(msg),
        }
    }
}

/// Authorize a workspace root for tool execution (`WorkspaceToolsPlugin`) with
/// structured error classification distinguishing missing/non-dir vs policy denials.
pub fn authorize_workspace_root_for_execution_detailed(
    ws: &Path,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
) -> Result<PathBuf, WorkspaceAuthError> {
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    authorize_workspace_root_for_execution_detailed_with_env(
        ws,
        default_workspace,
        is_cloud,
        caller_superadmin,
        allowed_env.as_deref(),
    )
}

pub(crate) fn authorize_workspace_root_for_execution_detailed_with_env(
    ws: &Path,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
    allowed_roots_env: Option<&str>,
) -> Result<PathBuf, WorkspaceAuthError> {
    let canon = fs::canonicalize(ws).map_err(|e| {
        WorkspaceAuthError::InvalidPath(format!(
            "invalid session workspace_root '{}': {e}",
            ws.display()
        ))
    })?;
    // Session roots are resolved at admission. Do not follow a replacement
    // symlink at the granted directory during observation or execution.
    if !fs::symlink_metadata(ws).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(WorkspaceAuthError::InvalidPath(format!(
            "session workspace_root '{}' is not a directory",
            ws.display()
        )));
    }
    validate_workspace_root_with_env(&canon, allowed_roots_env)
        .map_err(WorkspaceAuthError::PermissionDenied)?;

    let has_explicit_allowlist = allowed_roots_env.is_some_and(|s| !s.is_empty());
    if is_cloud && !caller_superadmin && !has_explicit_allowlist {
        let Some(default_ws) = default_workspace else {
            return Err(WorkspaceAuthError::PermissionDenied(
                "cloud profile requires an authorized default workspace root".into(),
            ));
        };
        let default_canon =
            fs::canonicalize(default_ws).unwrap_or_else(|_| default_ws.to_path_buf());
        if !canon.starts_with(&default_canon) {
            return Err(WorkspaceAuthError::PermissionDenied(format!(
                "session workspace_root '{}' escapes cloud tenant default workspace",
                canon.display()
            )));
        }
    }
    Ok(canon)
}

/// Authorize a workspace root for execution (`FsObservationPolicy` `WorkspaceAuthValidator`).
pub fn authorize_workspace_root_for_execution(
    ws: &Path,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
) -> Result<PathBuf, String> {
    authorize_workspace_root_for_execution_detailed(
        ws,
        default_workspace,
        is_cloud,
        caller_superadmin,
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) fn authorize_workspace_root_for_execution_with_env(
    ws: &Path,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
    allowed_roots_env: Option<&str>,
) -> Result<PathBuf, String> {
    authorize_workspace_root_for_execution_detailed_with_env(
        ws,
        default_workspace,
        is_cloud,
        caller_superadmin,
        allowed_roots_env,
    )
    .map_err(|e| e.to_string())
}

/// Validate a session `workspace_root` supplied on HTTP session create/update routes.
///
/// Enforces syntax, symlink canonicalization (for existing targets and existing non-root
/// ancestors), blocked system/home roots (`400`), `AGISTACK_ALLOWED_WORKSPACE_ROOTS` (`403`),
/// and Cloud non-superadmin containment under `default_workspace` (`403`).
pub fn validate_session_workspace_root_http(
    raw: &str,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
) -> Result<String, (u16, String)> {
    let allowed_env = std::env::var("AGISTACK_ALLOWED_WORKSPACE_ROOTS").ok();
    validate_session_workspace_root_http_with_env(
        raw,
        default_workspace,
        is_cloud,
        caller_superadmin,
        allowed_env.as_deref(),
    )
}

pub(crate) fn validate_session_workspace_root_http_with_env(
    raw: &str,
    default_workspace: Option<&Path>,
    is_cloud: bool,
    caller_superadmin: bool,
    allowed_roots_env: Option<&str>,
) -> Result<String, (u16, String)> {
    let valid = agistack_harness::validate_session_workspace_root_syntax(raw)
        .map_err(|err| (400u16, err))?;

    let candidate: PathBuf = if valid == "~" {
        resolve_home_dir().ok_or_else(|| {
            (
                400u16,
                "cannot resolve '~' because home directory is unavailable".into(),
            )
        })?
    } else if let Some(rest) = valid.strip_prefix("~/") {
        let home = resolve_home_dir().ok_or_else(|| {
            (
                400u16,
                "cannot resolve '~' because home directory is unavailable".into(),
            )
        })?;
        home.join(rest)
    } else {
        PathBuf::from(&valid)
    };

    let resolved: PathBuf = match fs::symlink_metadata(&candidate) {
        Ok(_) => {
            let canon = fs::canonicalize(&candidate).map_err(|e| {
                (
                    400u16,
                    format!("workspace_root '{valid}' cannot be resolved: {e}"),
                )
            })?;
            validate_not_blocked_root(&canon).map_err(|err| (400u16, err))?;
            if !canon.is_dir() {
                return Err((
                    400u16,
                    format!("workspace_root '{valid}' is not a directory"),
                ));
            }
            canon
        }
        Err(_) => {
            let mut probe = candidate.as_path();
            while fs::symlink_metadata(probe).is_err() {
                let Some(parent) = probe.parent() else {
                    break;
                };
                probe = parent;
            }
            if probe.parent().is_some() && fs::symlink_metadata(probe).is_ok() {
                let probe_canon = fs::canonicalize(probe).map_err(|e| {
                    (
                        400u16,
                        format!("workspace_root '{valid}' ancestor cannot be resolved: {e}"),
                    )
                })?;
                validate_not_blocked_root(&probe_canon).map_err(|err| (400u16, err))?;
                if !probe_canon.is_dir() {
                    return Err((
                        400u16,
                        format!("workspace_root '{valid}' ancestor is not a directory"),
                    ));
                }
                let suffix = candidate.strip_prefix(probe).unwrap_or(Path::new(""));
                let joined = probe_canon.join(suffix);
                validate_not_blocked_root(&joined).map_err(|err| (400u16, err))?;
                joined
            } else {
                candidate
            }
        }
    };

    validate_in_allowed_roots_env(&resolved, allowed_roots_env).map_err(|err| (403u16, err))?;

    let has_explicit_allowlist = allowed_roots_env.is_some_and(|s| !s.is_empty());
    if is_cloud && !caller_superadmin && !has_explicit_allowlist {
        if let Some(default_ws) = default_workspace {
            let default_canon =
                fs::canonicalize(default_ws).unwrap_or_else(|_| default_ws.to_path_buf());
            if !resolved.starts_with(&default_canon) {
                return Err((
                    403u16,
                    format!(
                        "session workspace_root '{}' escapes cloud tenant default workspace",
                        resolved.display()
                    ),
                ));
            }
        }
    }

    Ok(valid)
}
