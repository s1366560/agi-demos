//! Revalidate the workspace bound to a session-tool event at dispatch time.
use crate::{dev_workspace_auth, dev_workspace_fs};
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult};
use serde_json::Value;
use std::path::PathBuf;
const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";

/// Revalidate the same immutable grant snapshot passed to the tool. A folder
/// removed or replaced with a symlink must not expand an existing grant.
fn validate_snapshot(roots: Vec<PathBuf>) -> RuntimeResult<Vec<PathBuf>> {
    let denied = || RuntimeError::PermissionDenied {
        plugin: TOOLS_PLUGIN_ID.into(),
        capability: "workspace:root".into(),
        reason: "Workspace grant expired or points to another directory".into(),
    };
    if roots.is_empty() {
        return Err(denied());
    }
    for root in &roots {
        let canonical = root.canonicalize().map_err(|_| denied())?;
        if canonical != *root || !canonical.is_dir() {
            return Err(denied());
        }
        dev_workspace_fs::validate_workspace_root_allowed(&canonical).map_err(|_| denied())?;
    }
    Ok(roots)
}

/// A default turn may only use its original, still-mounted ordered roots.
/// Explicit sessions receive one validated root even when it is also primary.
pub fn resolve_call_roots(
    env: &agistack_plugin_sdk::native::EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
) -> RuntimeResult<Vec<PathBuf>> {
    let live = validate_snapshot(available)?;
    let root = env.payload.get("workspace_root");
    let frozen = env.payload.get("workspace_snapshot");
    if root.is_none() && frozen.is_none() {
        return Ok(vec![live[0].clone()]);
    }
    let denied = || RuntimeError::PermissionDenied {
        plugin: TOOLS_PLUGIN_ID.into(),
        capability: "workspace:root".into(),
        reason: "Workspace grant is invalid or no longer active".into(),
    };
    let session_id = env
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if env.source_plugin != "agistack.agent-runtime"
        || env.caller_auth_method != "session_tool"
        || session_id.is_none()
        || env.user_id.strip_prefix("session:") != session_id
    {
        return Err(denied());
    }
    let raw = root
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    let path = PathBuf::from(raw);
    if let Some(value) = frozen {
        if path != live[0] || (is_cloud && live.len() != 1) {
            return Err(denied());
        }
        let digest = crate::workspace_snapshot_digest(&live).map_err(|_| denied())?;
        if value.as_str() != Some(&digest) {
            return Err(denied());
        }
        return Ok(live);
    }
    let canonical = dev_workspace_auth::authorize_workspace_root_for_execution_detailed(
        &path,
        Some(&live[0]),
        is_cloud,
        env.caller_superadmin,
    )
    .map_err(|err| match err {
        dev_workspace_auth::WorkspaceAuthError::InvalidPath(msg) => RuntimeError::Other(msg),
        dev_workspace_auth::WorkspaceAuthError::PermissionDenied(reason) => {
            RuntimeError::PermissionDenied {
                plugin: TOOLS_PLUGIN_ID.into(),
                capability: "workspace:root".into(),
                reason,
            }
        }
    })?;
    Ok(vec![canonical])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn workspace_snapshot_rejects_a_symlink_replacing_a_granted_directory() {
        let container = tempfile::tempdir().unwrap();
        let base = container.path().canonicalize().unwrap();
        let folder = base.join("workspace");
        let other = base.join("other");
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(&other).unwrap();
        let snapshot = validate_snapshot(vec![folder.clone()]).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        std::os::unix::fs::symlink(other, folder).unwrap();
        assert!(validate_snapshot(snapshot).is_err());
    }
}
