//! Browser origin grants, capability grants, site credentials, and audit log HTTP handlers.

use super::*;

pub(super) fn browser_origin_grant_json(grant: &BrowserOriginGrant) -> Value {
    json!({
        "id": grant.id,
        "host": grant.host,
        "decision": grant.decision.as_str(),
        "source_hitl_request_id": grant.source_hitl_request_id,
        "created_at": grant.created_at,
    })
}

pub(super) async fn list_browser_origin_grants(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
) -> LocalJsonResult {
    let grants = state
        .session_store
        .list_active_browser_origin_grants()
        .map_err(local_store_error)?;
    let grants: Vec<Value> = grants.iter().map(browser_origin_grant_json).collect();
    Ok(Json(json!({ "grants": grants })))
}

pub(super) async fn revoke_browser_origin_grant(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
    Path(grant_id): Path<String>,
) -> LocalJsonResult {
    let grant = state
        .session_store
        .revoke_browser_origin_grant(&grant_id, &now_iso())
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "browser origin grant not found" })),
            )
        })?;
    Ok(Json(json!({
        "success": true,
        "grant": browser_origin_grant_json(&grant),
    })))
}

pub(super) fn browser_capability_grant_json(grant: &BrowserCapabilityGrant) -> Value {
    json!({
        "id": grant.id,
        "host": grant.host,
        "capability": grant.capability,
        "decision": grant.decision.as_str(),
        "source_hitl_request_id": grant.source_hitl_request_id,
        "created_at": grant.created_at,
    })
}

pub(super) async fn list_browser_capability_grants(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
) -> LocalJsonResult {
    let grants = state
        .session_store
        .list_active_browser_capability_grants()
        .map_err(local_store_error)?;
    let grants: Vec<Value> = grants.iter().map(browser_capability_grant_json).collect();
    Ok(Json(json!({ "grants": grants })))
}

pub(super) async fn revoke_browser_capability_grant(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
    Path(grant_id): Path<String>,
) -> LocalJsonResult {
    let grant = state
        .session_store
        .revoke_browser_capability_grant(&grant_id, &now_iso())
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "browser capability grant not found" })),
            )
        })?;
    Ok(Json(json!({
        "success": true,
        "grant": browser_capability_grant_json(&grant),
    })))
}

/// Metadata-only projection of a site credential — the password is brokered
/// by the vault and is never served over HTTP.
pub(super) fn browser_site_credential_json(credential: &BrowserSiteCredential) -> Value {
    json!({
        "id": credential.id,
        "origin": credential.origin,
        "username": credential.username,
        "created_at": credential.created_at,
    })
}

/// A bare consent host: lowercase, no scheme, credentials, port, or path.
pub(super) fn normalized_bare_host(value: &str) -> Option<String> {
    let host = value.trim().to_lowercase();
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    let parsed = Url::parse(&format!("https://{host}")).ok()?;
    if parsed.host_str() != Some(host.as_str())
        || parsed.port().is_some()
        || parsed.path() != "/"
        || !parsed.username().is_empty()
    {
        return None;
    }
    Some(host)
}

#[derive(Deserialize)]
pub(super) struct UpsertBrowserSiteCredentialBody {
    pub(super) origin: String,
    pub(super) username: String,
    pub(super) password: String,
}

pub(super) async fn upsert_browser_site_credential(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
    Json(body): Json<UpsertBrowserSiteCredentialBody>,
) -> LocalJsonResult {
    let Some(origin) = normalized_bare_host(&body.origin) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "origin must be a bare host (no scheme, port, path, or credentials)",
                "reason_code": "browser_site_credential_origin_invalid",
            })),
        ));
    };
    let username = body.username.trim();
    if username.is_empty() || username.len() > 254 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "username must contain 1 to 254 characters" })),
        ));
    }
    if body.password.is_empty() || body.password.len() > 4096 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "password must contain 1 to 4096 characters" })),
        ));
    }
    let created_at = now_iso();
    let credential_ref = state
        .site_credentials
        .save(&origin, username, &body.password, &created_at)
        .map_err(|error| {
            eprintln!("failed to store browser site credential in the vault: {error}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "detail": "site credential vault is unavailable",
                    "reason_code": "browser_site_credential_vault_unavailable",
                })),
            )
        })?;
    let credential = BrowserSiteCredential {
        id: format!("local-browser-site-credential-{}", Uuid::new_v4()),
        origin,
        username: username.to_string(),
        credential_ref,
        created_at,
        revoked_at: None,
    };
    state
        .session_store
        .upsert_browser_site_credential(&credential)
        .map_err(local_store_error)?;
    Ok(Json(json!({
        "success": true,
        "credential": browser_site_credential_json(&credential),
    })))
}

pub(super) async fn list_browser_site_credentials(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
) -> LocalJsonResult {
    let credentials = state
        .session_store
        .list_active_browser_site_credentials()
        .map_err(local_store_error)?;
    let credentials: Vec<Value> = credentials
        .iter()
        .map(browser_site_credential_json)
        .collect();
    Ok(Json(json!({ "credentials": credentials })))
}

pub(super) async fn revoke_browser_site_credential(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
    Path(credential_id): Path<String>,
) -> LocalJsonResult {
    let credential = state
        .session_store
        .revoke_browser_site_credential(&credential_id, &now_iso())
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "browser site credential not found" })),
            )
        })?;
    if let Err(error) = state.site_credentials.clear(&credential.credential_ref) {
        eprintln!("failed to clear browser site credential from the vault: {error}");
    }
    Ok(Json(json!({
        "success": true,
        "credential": browser_site_credential_json(&credential),
    })))
}

pub(super) const DEFAULT_BROWSER_AUDIT_LIMIT: u32 = 100;
pub(super) const MAX_BROWSER_AUDIT_LIMIT: u32 = 500;

#[derive(Deserialize)]
pub(super) struct BrowserActionAuditQuery {
    pub(super) limit: Option<u32>,
    pub(super) origin: Option<String>,
}

pub(super) async fn list_browser_action_audit_entries(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(_authenticated): Extension<AuthenticatedContext>,
    Query(query): Query<BrowserActionAuditQuery>,
) -> LocalJsonResult {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_BROWSER_AUDIT_LIMIT)
        .min(MAX_BROWSER_AUDIT_LIMIT);
    let origin = query
        .origin
        .as_deref()
        .map(|origin| origin.trim().to_lowercase())
        .filter(|origin| !origin.is_empty());
    let entries = state
        .session_store
        .list_browser_action_audit(limit, origin.as_deref())
        .map_err(local_store_error)?;
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "id": entry.id,
                "run_id": entry.run_id,
                "tool_name": entry.tool_name,
                "origin": entry.origin,
                "target_summary": entry.target_summary,
                "outcome": entry.outcome,
                "latency_ms": entry.latency_ms,
                "created_at": entry.created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "entries": entries })))
}
