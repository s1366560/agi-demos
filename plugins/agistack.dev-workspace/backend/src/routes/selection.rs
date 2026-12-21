//! Resolve an explicit session or draft without activating a saved profile.
use crate::{WorkspaceFolderPort, WorkspaceRegistryState};
use agistack_contracts::SessionWorkspaceBindingDto;
use agistack_plugin_sdk::native::{PluginHttpResponse, PrincipalContext};
use agistack_workspace_policy::git::verify_checkout;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

type Failure = (u16, String);

/// Events and HTTP previews use the same source-root and checkout validation.
pub(super) async fn resolve<P: WorkspaceFolderPort>(
    state: &Arc<RwLock<WorkspaceRegistryState<P>>>,
    mut selection: SessionWorkspaceBindingDto,
) -> Result<SessionWorkspaceBindingDto, Failure> {
    let unavailable = || (503, "workspace unavailable".to_owned());
    let stale = || (409, "workspace revision changed".to_owned());
    let roots = {
        let registry = state.read().map_err(|_| unavailable())?;
        if registry.revision() != selection.revision {
            return Err(stale());
        }
        registry
            .profile_roots(&selection.workspace_id)
            .ok_or_else(|| (403, "workspace is not available".into()))?
            .to_vec()
    };
    if selection.folders.is_empty() || selection.folders.len() > roots.len() {
        return Err((400, "select at least one folder, at most once each".into()));
    }
    let checked = tokio::task::spawn_blocking(move || -> Result<_, Failure> {
        let mut sources = BTreeSet::new();
        let mut targets = BTreeSet::new();
        for folder in &mut selection.folders {
            let source = Path::new(&folder.source_root);
            let target = Path::new(&folder.path);
            if !roots
                .iter()
                .any(|path| path.to_str() == Some(folder.source_root.as_str()))
            {
                return Err((403, "folder not in selected workspace".into()));
            }
            if !sources.insert(source) || !targets.insert(target) {
                return Err((400, "duplicate workspace folder".into()));
            }
            P::mounted(source).map_err(|e| (403, e))?;
            P::mounted(target).map_err(|e| (403, e))?;
            if source != target && folder.branch.is_none() && folder.head.is_none() {
                return Err((400, "select a worktree branch or detached HEAD".into()));
            }
            let actual = verify_checkout(
                source,
                target,
                folder.branch.as_deref(),
                folder.head.as_deref(),
            )
            .map_err(|e| (409, e))?;
            folder.branch = actual.branch;
            folder.head = actual.head;
        }
        Ok(selection)
    })
    .await
    .map_err(|_| unavailable())??;
    // A profile change during Git inspection invalidates the entire selection.
    if state.read().map_err(|_| unavailable())?.revision() != checked.revision {
        return Err(stale());
    }
    Ok(checked)
}

pub(crate) async fn selection_roots<P: WorkspaceFolderPort>(
    state: &Arc<RwLock<WorkspaceRegistryState<P>>>,
    principal: &PrincipalContext,
    raw: &str,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    if !principal.is_platform_superadmin() || principal.tenant_id != "default" {
        return Err(PluginHttpResponse::error(
            403,
            "workspace selection unavailable",
        ));
    }
    let selection = serde_json::from_str(raw)
        .map_err(|_| PluginHttpResponse::error(400, "invalid workspace selection"))?;
    let binding = resolve(state, selection)
        .await
        .map_err(|(status, message)| PluginHttpResponse::error(status, message))?;
    Ok(binding
        .folders
        .into_iter()
        .map(|f| PathBuf::from(f.path))
        .collect())
}

/// A task pins one repository checkout, not the global UI's current profile.
/// Resolve the original source membership and checkout at the latest revision.
pub(crate) async fn bot_snapshot<P: WorkspaceFolderPort>(
    state: &Arc<RwLock<WorkspaceRegistryState<P>>>,
    binding: Option<&serde_json::Value>,
) -> agistack_plugin_sdk::native::RuntimeResult<serde_json::Value> {
    use agistack_plugin_sdk::native::RuntimeError;
    use serde_json::json;
    let stale = || RuntimeError::Other("Bot workspace unavailable or changed".into());
    if let Some(input) = binding {
        let mut selected: SessionWorkspaceBindingDto =
            serde_json::from_value(input.clone()).map_err(|_| stale())?;
        selected.revision = state.read().map_err(|_| stale())?.revision();
        let checked = resolve(state, selected).await.map_err(|_| stale())?;
        let id = crate::registry::bot::checkout_id(&checked).ok_or_else(stale)?;
        return Ok(json!({"id":id, "binding":checked}));
    }
    let snapshot = state.read().map_err(|_| stale())?.clone();
    let revision = snapshot.revision();
    let candidates = tokio::task::spawn_blocking(move || snapshot.bot_choices())
        .await
        .map_err(|_| stale())?;
    if state.read().map_err(|_| stale())?.revision() != revision {
        return Err(stale());
    }
    Ok(candidates)
}
