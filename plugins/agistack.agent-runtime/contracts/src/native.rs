use agistack_plugin_sdk::native::{
    PluginHttpResponse, PrincipalContext, RuntimeError, ScopedHostApi,
};
use serde_json::Value;

use super::{
    normalize_tenant_id, validate_session_id, AuthorizeSession, SessionAuthError,
    AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE,
};

impl SessionAuthError {
    pub fn into_http_response(self) -> PluginHttpResponse {
        match self {
            Self::BadRequest(msg) => PluginHttpResponse::error(400, msg),
            Self::NotFound(msg) => PluginHttpResponse::error(404, msg),
            Self::Forbidden(msg) => PluginHttpResponse::error(403, msg),
            Self::Internal(msg) => PluginHttpResponse::error(500, msg),
        }
    }

    pub fn into_runtime_error(self) -> RuntimeError {
        match self {
            Self::Forbidden(reason) => RuntimeError::PermissionDenied {
                plugin: AGENT_RUNTIME_PLUGIN_ID.to_string(),
                capability: "session:tenant_isolation".to_string(),
                reason,
            },
            Self::BadRequest(msg) | Self::NotFound(msg) | Self::Internal(msg) => {
                RuntimeError::Other(msg)
            }
        }
    }
}

/// Only a reply for this exact session from the runtime that owns it
/// constitutes authorization. A missing owner must not become a default grant.
pub async fn request_session_owner(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: &str,
) -> Result<String, RuntimeError> {
    let sid = validate_session_id(session_id).map_err(SessionAuthError::into_runtime_error)?;
    let result = host
        .events_request_to(
            principal,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_AUTHORIZE,
            AuthorizeSession::existing(sid).payload(),
        )
        .await?;
    let owner = result
        .get("tenant_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tenant| !tenant.is_empty())
        .filter(|_| result.get("session_id").and_then(Value::as_str) == Some(sid))
        .ok_or_else(|| RuntimeError::Other("invalid session authorization response".into()))?;
    if !principal.is_platform_superadmin() && owner != normalize_tenant_id(&principal.tenant_id) {
        return Err(
            SessionAuthError::Forbidden("session belongs to another tenant".into())
                .into_runtime_error(),
        );
    }
    Ok(owner.to_owned())
}

/// Cross-plugin helper authorizing an existing session via `TOPIC_AGENT_CMD_AUTHORIZE`
/// (`create_if_missing: false`), mapping `PermissionDenied` -> 403, missing -> 404,
/// invalid `session_id` -> 400, and unavailable runtime -> 503.
pub async fn authorize_session_via_bus(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: &str,
) -> Result<String, PluginHttpResponse> {
    let sid = validate_session_id(session_id).map_err(SessionAuthError::into_http_response)?;
    match request_session_owner(host, principal, sid).await {
        Ok(owner) => Ok(owner),
        Err(RuntimeError::PermissionDenied { reason, .. }) => {
            Err(PluginHttpResponse::error(403, reason))
        }
        Err(RuntimeError::Other(msg)) if msg.contains("not found") => {
            Err(PluginHttpResponse::error(404, msg))
        }
        Err(RuntimeError::Other(msg)) if msg.contains("session_id must not") => {
            Err(PluginHttpResponse::error(400, msg))
        }
        Err(err) => Err(PluginHttpResponse::error(503, err.to_string())),
    }
}
