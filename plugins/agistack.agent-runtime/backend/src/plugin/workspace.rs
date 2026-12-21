//! The workspace provider resolves Git and profile membership. A legacy
//! provider returning the global snapshot cannot satisfy a selection request.
use agistack_contracts::SessionWorkspaceBindingDto;
use agistack_core::agent::session::SessionWorkspaceBinding;
use agistack_dev_workspace_contracts::{DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_SNAPSHOT};
use agistack_plugin_sdk::native::{
    PluginHttpResponse, PrincipalContext, RuntimeError, ScopedHostApi,
};
use serde_json::json;

pub(super) async fn resolve_binding(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    selection: SessionWorkspaceBindingDto,
    legacy_root: Option<&str>,
) -> Result<SessionWorkspaceBinding, PluginHttpResponse> {
    let forbidden = || PluginHttpResponse::error(403, "desktop workspace selection denied");
    let unavailable = || PluginHttpResponse::error(503, "workspace selection unavailable");
    if !matches!(host.runtime_profile(), "desktop" | "test")
        || !principal.is_platform_superadmin()
        || principal.tenant_id != "default"
        || host
            .check_principal_permission(principal, "agistack.dev-workspace:read")
            .is_err()
    {
        return Err(forbidden());
    }
    if selection.workspace_id.trim().is_empty()
        || selection.revision == 0
        || selection.folders.is_empty()
    {
        return Err(PluginHttpResponse::error(
            400,
            "workspace selection is incomplete",
        ));
    }
    if legacy_root.is_some_and(|root| root != selection.folders[0].path) {
        return Err(PluginHttpResponse::error(
            400,
            "conflicting workspace roots",
        ));
    }

    let reply = host
        .events_request_to(
            principal,
            DEV_WORKSPACE_PLUGIN_ID,
            TOPIC_WORKSPACE_SNAPSHOT,
            json!({"selection": selection}),
        )
        .await
        .map_err(|err| match err {
            RuntimeError::PermissionDenied { .. } => forbidden(),
            _ => unavailable(),
        })?;
    if let Some(message) = reply["error"].as_str() {
        let status = match reply["status"].as_u64() {
            Some(400) => 400,
            Some(403) => 403,
            Some(409) => 409,
            _ => 503,
        };
        return Err(PluginHttpResponse::error(status, message));
    }
    let binding: SessionWorkspaceBindingDto =
        serde_json::from_value(reply.get("binding").ok_or_else(unavailable)?.clone())
            .map_err(|_| unavailable())?;
    if binding.workspace_id != selection.workspace_id
        || binding.revision != selection.revision
        || binding.folders.len() != selection.folders.len()
        || binding
            .folders
            .iter()
            .zip(&selection.folders)
            .any(|(resolved, selected)| {
                resolved.path != selected.path
                    || resolved.source_root != selected.source_root
                    || (selected.branch.is_some() && resolved.branch != selected.branch)
                    || (selected.branch.is_none()
                        && selected.head.as_deref().is_some_and(|head| {
                            resolved.branch.is_some()
                                || !resolved
                                    .head
                                    .as_deref()
                                    .is_some_and(|actual| actual.starts_with(head))
                        }))
            })
    {
        return Err(PluginHttpResponse::error(
            409,
            "workspace selection changed",
        ));
    }
    Ok(binding.into())
}

/// A managed Bot root is already canonical and was just revalidated by
/// tools.bot.root. The private Agent must also have execution access to that
/// exact directory under the session policy. Never follow a replacement.
pub(super) async fn private_root(
    requested: &str,
    default: Option<std::path::PathBuf>,
    cloud: bool,
    superadmin: bool,
) -> Option<String> {
    let path = std::path::PathBuf::from(requested);
    tokio::task::spawn_blocking(move || {
        let canonical =
            agistack_workspace_policy::dev_workspace_auth::authorize_workspace_root_for_execution(
                &path,
                default.as_deref(),
                cloud,
                superadmin,
            )
            .ok()?;
        (canonical == path)
            .then(|| path.to_str().map(str::to_owned))
            .flatten()
    })
    .await
    .ok()?
}
