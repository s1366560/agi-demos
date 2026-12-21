//! Revalidate the workspace bound to a session-tool event at dispatch time.
use crate::{dev_workspace_auth, dev_workspace_fs};
use agistack_core::agent::session::SessionWorkspaceBinding;
use agistack_plugin_sdk::native::{EventEnvelope, RuntimeError, RuntimeResult};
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
/// A fixed session receives only its own roots, independent of the active project.
pub fn resolve_call_roots(
    env: &EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
) -> RuntimeResult<Vec<PathBuf>> {
    resolve_scoped_call_roots(env, available, is_cloud, None)
}

/// A binding comes from the harness' immutable turn scope, never the wire.
pub fn resolve_scoped_call_roots(
    env: &EventEnvelope,
    available: Vec<PathBuf>,
    is_cloud: bool,
    binding: Option<(&str, &SessionWorkspaceBinding)>,
) -> RuntimeResult<Vec<PathBuf>> {
    let root = env.payload.get("workspace_root");
    let frozen = env.payload.get("workspace_snapshot");

    let denied = || RuntimeError::PermissionDenied {
        plugin: TOOLS_PLUGIN_ID.into(),
        capability: "workspace:root".into(),
        reason: "Workspace grant is invalid or no longer active".into(),
    };
    if env.payload.get("workspace_binding").is_some() {
        return Err(denied());
    }
    if root.is_none() && frozen.is_none() && binding.is_none() {
        return Ok(vec![validate_snapshot(available)?[0].clone()]);
    }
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
    if let Some((owner, _)) = binding.filter(|(_, b)| b.is_no_workspace()) {
        // Only the network-only tool can run without a filesystem. Never
        // substitute a startup folder, including for a forged tool request.
        return if Some(owner) == session_id
            && env.topic == "tools.invoke.web_fetch"
            && root.is_none()
        {
            Ok(Vec::new())
        } else {
            Err(denied())
        };
    }
    let raw = root
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    let path = PathBuf::from(raw);
    if let Some((owner, selection)) = binding {
        if Some(owner) != session_id
            || available.is_empty()
            || is_cloud
            || env.tenant_id != "default"
        {
            return Err(denied());
        }
        // The turn was checked before model invocation. Prompt middleware
        // needs only a fresh path check. Tool calls also recheck Git state.
        let roots = if env.topic == "prompt.assemble" {
            validate_snapshot(
                selection
                    .folders
                    .iter()
                    .map(|f| PathBuf::from(&f.path))
                    .collect(),
            )?
        } else {
            crate::bound_workspace_roots(selection).map_err(|_| denied())?
        };
        let digest = crate::workspace_snapshot_digest(&roots).map_err(|_| denied())?;
        if roots.first() != Some(&path)
            || frozen
                .and_then(Value::as_str)
                .and_then(|s| s.strip_prefix("bound:"))
                != Some(&digest)
        {
            return Err(denied());
        }
        return Ok(roots);
    }
    let live = validate_snapshot(available)?;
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

    #[test]
    fn workspace_binding_rejects_spoofed_expired_or_conflicting_scopes() {
        use agistack_plugin_sdk::native::{EventEnvelope, PrincipalContext};
        use serde_json::json;

        let active = tempfile::tempdir().unwrap();
        let granted = tempfile::tempdir().unwrap();
        let path = granted.path().canonicalize().unwrap();
        let principal = PrincipalContext {
            auth_method: "session_tool".into(),
            user_id: "session:one".into(),
            ..PrincipalContext::anonymous("default")
        };
        let selection = serde_json::from_value(json!({
            "workspace_id":"original", "revision":4,
            "folders":[{"source_root":path,"path":path}]
        }))
        .unwrap();
        let digest = crate::workspace_snapshot_digest(std::slice::from_ref(&path)).unwrap();
        let mut env = EventEnvelope::new(
            "tools.invoke.read",
            "agistack.agent-runtime",
            &principal,
            json!({
                "session_id":"one", "workspace_root": path,
                "workspace_snapshot":format!("bound:{digest}")
            }),
        );
        let live = vec![active.path().canonicalize().unwrap()];
        let empty = SessionWorkspaceBinding::no_workspace();
        for topic in [
            "tools.invoke.list",
            "tools.invoke.bash",
            "tools.invoke.web_fetch",
        ] {
            let request = EventEnvelope::new(
                topic,
                "agistack.agent-runtime",
                &principal,
                json!({"session_id":"one"}),
            );
            let result =
                resolve_scoped_call_roots(&request, live.clone(), false, Some(("one", &empty)));
            if topic == "tools.invoke.web_fetch" {
                assert!(result.unwrap().is_empty());
            } else {
                assert!(result.is_err());
            }
            assert!(resolve_scoped_call_roots(
                &request,
                live.clone(),
                false,
                Some(("other", &empty))
            )
            .is_err());
        }
        let resolve = |env: &EventEnvelope, roots, cloud| {
            resolve_scoped_call_roots(env, roots, cloud, Some(("one", &selection)))
        };
        assert_eq!(resolve(&env, live.clone(), false).unwrap(), [path]);
        assert!(resolve_call_roots(&env, live.clone(), false).is_err());
        assert!(
            resolve_scoped_call_roots(&env, live.clone(), false, Some(("two", &selection)))
                .is_err()
        );
        assert!(resolve(&env, Vec::new(), false).is_err());
        assert!(resolve(&env, live.clone(), true).is_err());
        env.source_plugin = "other".into();
        assert!(resolve(&env, live.clone(), false).is_err());
        env.source_plugin = "agistack.agent-runtime".into();
        env.payload["workspace_binding"] = json!(selection);
        assert!(resolve(&env, live.clone(), false).is_err());
        env.payload
            .as_object_mut()
            .unwrap()
            .remove("workspace_binding");
        env.payload["workspace_snapshot"] = json!("forged");
        assert!(resolve(&env, live.clone(), false).is_err());
        env.payload = json!({});
        assert!(resolve(&env, live, false).is_err());
    }
}
