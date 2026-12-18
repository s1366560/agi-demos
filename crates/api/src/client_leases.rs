//! Panel references are authenticated management calls. Only their immutable
//! module and combo GET routes accept restricted browser cookies.
use agistack_plugins::ui::{UiLeaseError, UiLeaseSnapshot};
use agistack_runtime::PrincipalContext;
use axum::extract::{Extension, OriginalUri, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::json;

use crate::client_assets::{combo_response, module_response};
use crate::client_tickets::{self, lease_owner, AssetAccess};
use crate::contracts_host::{
    ClientBootGraphDto, ClientBootPluginDto, UiAssemblyDto, UiLeaseDto, UiLeaseRequestDto,
};
use crate::state::ApiState;

pub(crate) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/ui/leases", get(list).post(acquire))
        .route("/ui/leases/{lease}/renew", post(renew))
        .route("/ui/leases/{lease}", delete(release))
        .route("/ui/leases/logout", post(logout))
}

pub(crate) fn resource_routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/v1/plugins/{id}/leases/{lease}/modules/{rev}/{*path}",
            get(module),
        )
        .route("/api/v1/plugins/leases/{lease}/combo.mjs", get(combo))
        .route("/api/v1/plugins/leases/{lease}/combo.mjs.map", get(combo))
}

fn status(err: UiLeaseError) -> StatusCode {
    match err {
        UiLeaseError::Missing => StatusCode::NOT_FOUND,
        UiLeaseError::Invalid => StatusCode::BAD_REQUEST,
        UiLeaseError::Conflict => StatusCode::CONFLICT,
        UiLeaseError::Capacity => StatusCode::TOO_MANY_REQUESTS,
        UiLeaseError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(crate) fn module_url(id: &str, key: &str, rev: &str, entry: &str) -> String {
    format!("/api/v1/plugins/{id}/leases/{key}/modules/{rev}/{entry}")
}

fn project(snapshot: UiLeaseSnapshot) -> UiLeaseDto {
    let key = snapshot.lease_id;
    let mut assembly = UiAssemblyDto::from(snapshot.assembly);
    assembly.parallel_plugins = Some(vec![snapshot.plugin_id.clone()]);
    assembly.plugin_generations = Some(
        snapshot
            .modules
            .iter()
            .map(|(id, _)| (id.clone(), snapshot.generation.clone()))
            .collect(),
    );
    let mut configs = snapshot.configs;
    let plugins = snapshot
        .modules
        .into_iter()
        .map(|(id, row)| {
            let entries = row
                .entries
                .iter()
                .map(|entry| module_url(&id, &key, &row.revision, entry))
                .collect();
            let config = configs.remove(&id).unwrap_or_else(|| json!({}));
            ClientBootPluginDto {
                version: Some(row.version),
                plugin_id: id,
                rev: row.revision,
                entries,
                external_imports: row.imports,
                config,
            }
        })
        .collect();
    UiLeaseDto {
        lease_id: key,
        plugin_id: snapshot.plugin_id,
        scope: snapshot.scope,
        entry: snapshot.entry,
        generation: snapshot.generation,
        expires_at_ms: snapshot.expires_at_ms,
        graph: ClientBootGraphDto { plugins },
        assembly,
    }
}

fn response(
    state: &ApiState,
    principal: &PrincipalContext,
    headers: &HeaderMap,
    rows: Vec<UiLeaseDto>,
    list: bool,
) -> Result<Response, StatusCode> {
    let mut result = if list {
        Json(&rows).into_response()
    } else {
        Json(rows.first().ok_or(StatusCode::NOT_FOUND)?).into_response()
    };
    result
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if principal.auth_method == "jwt" {
        for row in rows {
            let cookie =
                client_tickets::issue_for(state, headers, &row.graph, Some(&row.lease_id))?;
            result.headers_mut().append(header::SET_COOKIE, cookie);
        }
    }
    Ok(result)
}

async fn list(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let owner = lease_owner(&state, &principal, &headers)?;
    let _issuing = state.asset_tickets.leases.read().await;
    let rows = state
        .plugin_manager
        .list_ui_leases(&owner)
        .await
        .map_err(status)?;
    response(
        &state,
        &principal,
        &headers,
        rows.into_iter().map(project).collect(),
        true,
    )
}

async fn acquire(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
    Json(req): Json<UiLeaseRequestDto>,
) -> Result<Response, StatusCode> {
    let owner = lease_owner(&state, &principal, &headers)?;
    let _issuing = state.asset_tickets.leases.read().await;
    let row = state
        .plugin_manager
        .acquire_ui_lease(
            &owner,
            &principal,
            agistack_plugins::ui::UiLeaseRequest {
                plugin_id: &req.plugin_id,
                scope: &req.scope,
                entry: &req.entry,
                expected_lease_id: req.expected_lease_id.as_deref(),
                session_id: req.session_id.as_deref(),
            },
        )
        .await
        .map_err(status)?;
    response(&state, &principal, &headers, vec![project(row)], false)
}

async fn renew(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<Response, StatusCode> {
    let owner = lease_owner(&state, &principal, &headers)?;
    let _issuing = state.asset_tickets.leases.read().await;
    let row = state
        .plugin_manager
        .ui_lease(&owner, &key, Some(&principal))
        .await
        .map_err(status)?;
    response(&state, &principal, &headers, vec![project(row)], false)
}

async fn release(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Result<Response, StatusCode> {
    close(&state, &principal, &headers, Some(&key)).await
}

async fn logout(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    close(&state, &principal, &headers, None).await
}

async fn close(
    state: &ApiState,
    principal: &PrincipalContext,
    headers: &HeaderMap,
    key: Option<&str>,
) -> Result<Response, StatusCode> {
    let owner = lease_owner(state, principal, headers)?;
    let _closing = state.asset_tickets.leases.write().await;
    let result = state.plugin_manager.release_ui_leases(&owner, key).await;
    let mut response = StatusCode::NO_CONTENT.into_response();
    // Logout must revoke credentials even if persistent cleanup failed.
    // Never echo an unverified path parameter into a cookie name.
    if principal.auth_method == "jwt" && (key.is_none() || result.is_ok()) {
        for cookie in client_tickets::revoke(state, headers, key)? {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
    }
    result.map_err(status)?;
    Ok(response)
}

async fn module(
    State(state): State<ApiState>,
    Path((id, key, rev, path)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let (access, owner) = AssetAccess::leased(&state, &headers, &key)?;
    if !access.permits(&id, &rev) {
        return Err(StatusCode::NOT_FOUND);
    }
    let (mime, data) = state
        .plugin_manager
        .ui_lease_asset(&owner, &key, &id, &rev, &path)
        .await
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(module_response(mime, data))
}

async fn combo(
    State(state): State<ApiState>,
    Path(key): Path<String>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let (access, owner) = AssetAccess::leased(&state, &headers, &key)?;
    let row = state
        .plugin_manager
        .ui_lease(&owner, &key, None)
        .await
        .map_err(status)?;
    combo_response(uri, access, row.modules, Some(&key))
}
