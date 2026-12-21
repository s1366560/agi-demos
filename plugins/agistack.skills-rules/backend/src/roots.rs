//! Authorized workspace-root resolution helpers for `agistack.skills-rules` routes.

use std::path::PathBuf;
use std::sync::Arc;

use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_dev_workspace_contracts::{
    WorkspaceAccess, DEV_WORKSPACE_PLUGIN_ID, TOPIC_WORKSPACE_SNAPSHOT,
};
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginHttpResponse, PrincipalContext, RuntimeError, ScopedHostApi,
};
use serde_json::json;

/// Resolve authorized workspace roots for skill reads, preserving access to
/// user/plugin/runtime skills even when no workspace folder is mounted.
pub(crate) async fn resolve_skill_roots(
    host: &ScopedHostApi,
    access: &Arc<dyn WorkspaceAccess>,
    available: Vec<PathBuf>,
    req: &PluginHttpRequest,
    allow_selection: bool,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    if req.query_param("workspace").is_some_and(|v| v == "none") {
        if let Some(sid) = req.query_param("session_id") {
            authorize_existing_session(host, &req.principal, sid).await?;
        }
        return Ok(Vec::new());
    }
    if let Some(sid) = req.query_param("session_id") {
        if available.is_empty() {
            authorize_existing_session(host, &req.principal, sid).await?;
            return Ok(Vec::new());
        }
        return access
            .session_roots(host, available, &req.principal, sid, false)
            .await;
    }
    if allow_selection {
        if let Some(raw) = req.query_param("selection") {
            return preview_folders(host, &req.principal, raw).await;
        }
    }
    Ok(available)
}

async fn authorize_existing_session(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    sid: &str,
) -> Result<(), PluginHttpResponse> {
    host.events_request_to(
        principal,
        AGENT_RUNTIME_PLUGIN_ID,
        TOPIC_AGENT_CMD_AUTHORIZE,
        json!({ "session_id": sid, "create_if_missing": false }),
    )
    .await
    .map(|_| ())
    .map_err(|err| match err {
        RuntimeError::PermissionDenied { reason, .. } => PluginHttpResponse::error(403, reason),
        RuntimeError::Other(msg) if msg.contains("not found") => {
            PluginHttpResponse::error(404, msg)
        }
        err => PluginHttpResponse::error(503, err.to_string()),
    })
}

/// Preview only the directories the desktop workspace owner has authenticated.
async fn preview_folders(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    raw: &str,
) -> Result<Vec<PathBuf>, PluginHttpResponse> {
    let denied = || PluginHttpResponse::error(403, "workspace selection unavailable");
    if !matches!(host.runtime_profile(), "desktop" | "test")
        || principal.tenant_id != "default"
        || !principal.is_platform_superadmin()
        || host
            .check_principal_permission(principal, "agistack.dev-workspace:read")
            .is_err()
    {
        return Err(denied());
    }
    let selection: agistack_core::agent::session::SessionWorkspaceBinding =
        serde_json::from_str(raw)
            .map_err(|_| PluginHttpResponse::error(400, "invalid workspace selection"))?;
    let mut result = host
        .events_request_to(
            principal,
            DEV_WORKSPACE_PLUGIN_ID,
            TOPIC_WORKSPACE_SNAPSHOT,
            json!({ "selection": selection }),
        )
        .await
        .map_err(|_| denied())?;
    let binding: agistack_core::agent::session::SessionWorkspaceBinding =
        serde_json::from_value(result["binding"].take()).map_err(|_| denied())?;
    if binding.workspace_id != selection.workspace_id
        || binding.revision != selection.revision
        || binding.folders.is_empty()
        || binding.folders.len() != selection.folders.len()
        || binding
            .folders
            .iter()
            .zip(&selection.folders)
            .any(|(a, b)| a.source_root != b.source_root || a.path != b.path)
    {
        return Err(denied());
    }
    Ok(binding
        .folders
        .into_iter()
        .map(|f| PathBuf::from(f.path))
        .collect())
}
