//! Desktop launch capability, session auth middleware, and identity catalog routes.

use super::*;

pub(super) async fn require_launch_capability(
    State(state): State<Arc<LocalRuntimeState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    if request_has_launch_capability(request.headers(), &state.api_token) {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "local runtime launch capability required" })),
        )
            .into_response()
    }
}

pub(super) async fn require_user_session(
    State(state): State<Arc<LocalRuntimeState>>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    let credential = bearer_credential(request.headers())
        .or_else(|| websocket_protocol_credential(request.headers(), "memstack.auth"));
    let authenticated = credential.and_then(|credential| {
        state
            .session_store
            .validate_session_credential(credential, Utc::now().timestamp_millis())
            .ok()
            .flatten()
    });
    let Some(authenticated) = authenticated else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "authenticated desktop session required" })),
        )
            .into_response();
    };
    request.extensions_mut().insert(authenticated);
    next.run(request).await
}

pub(super) async fn require_active_scope(
    State(state): State<Arc<LocalRuntimeState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let Some(authenticated) = request.extensions().get::<AuthenticatedContext>() else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "authenticated desktop session required" })),
        )
            .into_response();
    };
    let (tenant_id, project_id) = path_workspace_scope(request.uri().path());
    let tenant_matches = tenant_id
        .map(|value| value == authenticated.workspace.tenant_id)
        .unwrap_or(true);
    let project_matches = project_id
        .map(|value| value == authenticated.workspace.project_id)
        .unwrap_or(true);
    if !tenant_matches || !project_matches {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "request is outside the active workspace context" })),
        )
            .into_response();
    }
    if let Some(owner) = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .and_then(|path| local_feature_authority_v2::owner(path.as_str()))
    {
        if let Err(code) = local_feature_authority_v2::require_feature(&state, authenticated, owner)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({"code":code,"detail":"Feature is unavailable in this project"})),
            )
                .into_response();
        }
    }
    next.run(request).await
}

pub(super) fn request_has_launch_capability(headers: &HeaderMap, expected: &str) -> bool {
    if headers
        .get("x-agistack-launch")
        .and_then(|value| value.to_str().ok())
        == Some(expected)
    {
        return true;
    }
    if websocket_protocol_credential(headers, "memstack.launch") == Some(expected) {
        return true;
    }
    bearer_credential(headers) == Some(expected)
        || websocket_protocol_credential(headers, "memstack.auth") == Some(expected)
}

pub(super) fn bearer_credential(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

pub(super) fn websocket_protocol_credential<'a>(
    headers: &'a HeaderMap,
    marker: &str,
) -> Option<&'a str> {
    let protocols: Vec<&str> = headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(',').map(str::trim))
        .collect();
    protocols
        .windows(2)
        .find(|pair| pair[0] == marker)
        .map(|pair| pair[1])
}

pub(super) fn path_workspace_scope(path: &str) -> (Option<&str>, Option<&str>) {
    let segments = path.trim_matches('/').split('/').collect::<Vec<_>>();
    match segments.as_slice() {
        ["api", "v1", "tenants", tenant_id, "projects", project_id, ..] => {
            (Some(tenant_id), Some(project_id))
        }
        ["api", "v1", "projects", project_id, ..] => (None, Some(project_id)),
        _ => (None, None),
    }
}

pub(super) async fn sign_out(
    State(state): State<Arc<LocalRuntimeState>>,
    headers: HeaderMap,
) -> LocalJsonResult {
    let Some(credential) = bearer_credential(&headers) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "authenticated desktop session required" })),
        ));
    };
    let revoked = state
        .session_store
        .revoke_session_with_id(credential, Utc::now().timestamp_millis())
        .map_err(local_store_error)?;
    let Some(session_id) = revoked else {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "authenticated desktop session required" })),
        ));
    };
    state.revoke_session_runs(&session_id).await;
    Ok(Json(json!({ "success": true })))
}

pub(super) async fn auth_me(
    Extension(authenticated): Extension<AuthenticatedContext>,
) -> LocalJsonResult {
    serde_json::to_value(authenticated.user)
        .map(Json)
        .map_err(|error| local_store_error(error.to_string()))
}

pub(super) const IDENTITY_CATALOG_DEFAULT_PAGE_SIZE: usize = 20;
pub(super) const IDENTITY_CATALOG_MAX_PAGE_SIZE: usize = 100;

pub(super) fn default_identity_catalog_page() -> usize {
    1
}

pub(super) fn default_identity_catalog_page_size() -> usize {
    IDENTITY_CATALOG_DEFAULT_PAGE_SIZE
}

#[derive(Debug, Deserialize)]
pub(super) struct TenantListQuery {
    #[serde(default = "default_identity_catalog_page")]
    pub(super) page: usize,
    #[serde(default = "default_identity_catalog_page_size")]
    pub(super) page_size: usize,
}

pub(super) fn identity_catalog_page_bounds(
    page: usize,
    page_size: usize,
) -> Result<(usize, usize), (StatusCode, Json<Value>)> {
    if page == 0 || !(1..=IDENTITY_CATALOG_MAX_PAGE_SIZE).contains(&page_size) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "invalid identity catalog pagination" })),
        ));
    }
    let offset = page
        .checked_sub(1)
        .and_then(|value| value.checked_mul(page_size))
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "invalid identity catalog pagination" })),
            )
        })?;
    Ok((offset, page_size))
}

pub(super) async fn list_tenants(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Query(query): Query<TenantListQuery>,
) -> LocalJsonResult {
    let tenants = state
        .session_store
        .list_user_tenants(&authenticated.user.user_id)
        .map_err(local_store_error)?;
    let total = tenants.len();
    let (offset, page_size) = identity_catalog_page_bounds(query.page, query.page_size)?;
    let tenants = tenants
        .into_iter()
        .skip(offset)
        .take(page_size)
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "tenants": tenants,
        "total": total,
        "page": query.page,
        "page_size": query.page_size,
    })))
}

#[derive(Debug, Deserialize)]
pub(super) struct ProjectListQuery {
    pub(super) tenant_id: Option<String>,
    #[serde(default = "default_identity_catalog_page")]
    pub(super) page: usize,
    #[serde(default = "default_identity_catalog_page_size")]
    pub(super) page_size: usize,
}

pub(super) async fn list_projects(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Query(query): Query<ProjectListQuery>,
) -> LocalJsonResult {
    let tenant_id = query
        .tenant_id
        .as_deref()
        .unwrap_or(&authenticated.workspace.tenant_id);
    let projects = state
        .session_store
        .list_user_projects(&authenticated.user.user_id, tenant_id)
        .map_err(auth_context_error)?;
    let total = projects.len();
    let (offset, page_size) = identity_catalog_page_bounds(query.page, query.page_size)?;
    let projects = projects
        .into_iter()
        .skip(offset)
        .take(page_size)
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "projects": projects,
        "total": total,
        "page": query.page,
        "page_size": query.page_size,
    })))
}
