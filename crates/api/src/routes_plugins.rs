//! Host Plugin Lifecycle, Market Hub, Permissions, and Sandboxed UI Asset routes
//! mounted strictly under `/api/v1/plugins/*`.

use agistack_plugins::{MarketSearchQuery, PluginLogQuery};
use agistack_runtime::{
    PrincipalContext, HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_INSPECT,
    HOST_PERM_PLUGINS_MANAGE,
};
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts_host::{
    format_ui_slot, UpdatePluginPermissionsRequest, UpdatePluginPermissionsResponse,
};
use crate::contracts_plugins::{
    CompatibilityExemptionDto, MarketIndexConfigDto, MarketSearchResponseDto, MarketVersionDto,
    PluginConfigUpdateRequest, PluginConfigUpdateResponse, PluginDiagnosticsDto, PluginInspectDto,
    PluginInspectRequest, PluginInstallRequestDto, PluginLogEntryDto, PluginOverviewDto,
    PluginTaskDto, PluginToggleRequest, PluginToggleResponse, SetExemptionRequest,
};
use crate::state::ApiState;

pub fn plugin_api_routes() -> Router<ApiState> {
    Router::new()
        .route("/plugins", get(list_plugins_overview))
        .route("/plugins/inspect", post(inspect_plugin))
        .route("/plugins/install", post(install_plugin))
        .route("/plugins/tasks", get(list_plugin_tasks))
        .route("/plugins/tasks/{id}", get(get_plugin_task))
        .route("/plugins/tasks/{id}/cancel", post(cancel_plugin_task))
        .route(
            "/plugins/market/indexes",
            get(list_market_indexes).put(replace_market_indexes),
        )
        .route("/plugins/market/search", get(search_market))
        .route("/plugins/market/{id}/versions", get(list_market_versions))
        .route(
            "/plugins/exemptions",
            get(list_exemptions).post(set_exemption),
        )
        .route("/plugins/exemptions/{id}", delete(revoke_exemption))
        .route("/plugins/logs", get(query_logs).delete(clear_logs))
        .route("/plugins/diagnostics", get(get_diagnostics))
        .route("/plugins/{id}/toggle", post(toggle_plugin))
        .route(
            "/plugins/{id}/config",
            get(get_plugin_config).put(update_plugin_config),
        )
        .route("/plugins/{id}/permissions", put(update_plugin_permissions))
        .route("/plugins/{id}/assets/{*path}", get(serve_plugin_asset))
        .route("/plugins/{id}/update", post(update_plugin))
        .route("/plugins/{id}", delete(uninstall_plugin))
}

fn require_perm(
    state: &ApiState,
    principal: &PrincipalContext,
    perm: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    state
        .kernel
        .permissions()
        .check_principal_permission(principal, perm)
        .map_err(|detail| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "permission": perm, "detail": detail })),
            )
        })
}

fn require_superadmin(principal: &PrincipalContext) -> Result<(), (StatusCode, Json<Value>)> {
    if principal.is_platform_superadmin() {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "platform superadmin privilege is required for host plugin administration"
            })),
        ))
    }
}

fn require_plugin_admin(
    state: &ApiState,
    principal: &PrincipalContext,
    perm: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    require_superadmin(principal)?;
    require_perm(state, principal, perm)
}

fn bad_request(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

async fn list_plugins_overview(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<PluginOverviewDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let pm = &state.plugin_manager;
    let plugins = pm
        .list_plugins()
        .await
        .into_iter()
        .map(Into::into)
        .collect();
    let tasks = pm.tasks().list().into_iter().map(Into::into).collect();
    let pending_restarts = pm.pending_restarts().into_iter().map(Into::into).collect();
    let assembly = pm.ui_assembly().await;
    let active_ui_slots = assembly
        .slots
        .into_iter()
        .map(|s| format_ui_slot(s.slot))
        .collect();
    let dependency_edges = state
        .kernel
        .context()
        .dependency_edges()
        .into_iter()
        .map(|(a, b)| [a, b])
        .collect();
    Ok(Json(PluginOverviewDto {
        plugins,
        tasks,
        pending_restarts,
        active_ui_slots,
        dependency_edges,
    }))
}

async fn inspect_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginInspectRequest>,
) -> Result<Json<PluginInspectDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let detail = state
        .plugin_manager
        .inspect_spec(&req.spec)
        .await
        .map_err(bad_request)?;
    Ok(Json(detail.into()))
}

async fn install_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginInstallRequestDto>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let task = state
        .plugin_manager
        .enqueue_install(req.into())
        .map_err(bad_request)?;
    Ok(Json(task.into()))
}

async fn toggle_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Json(req): Json<PluginToggleRequest>,
) -> Result<Json<PluginToggleResponse>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let res = state
        .plugin_manager
        .toggle_plugin(&id, req.enabled, req.cascade)
        .await
        .map_err(bad_request)?;
    Ok(Json(res.into()))
}

#[derive(Deserialize)]
struct PluginConfigQuery {
    #[serde(default)]
    versioned: bool,
}

fn config_error(message: String) -> (StatusCode, Json<Value>) {
    use agistack_contracts::recovery::{FailureDomain, FailureInfo};
    let (status, code) = match message.as_str() {
        "CONFIG_CONFLICT" => (StatusCode::CONFLICT, "CONFIG_CONFLICT"),
        "CONFIG_SAVE_FAILED" => (StatusCode::INTERNAL_SERVER_ERROR, "CONFIG_SAVE_FAILED"),
        "CONFIG_VAULT_ERROR" => (StatusCode::SERVICE_UNAVAILABLE, "CONFIG_VAULT_ERROR"),
        "CONFIG_RECOVERY_PENDING" => (StatusCode::SERVICE_UNAVAILABLE, "CONFIG_RECOVERY_PENDING"),
        "CONFIG_APPLY_FAILED" => (StatusCode::BAD_REQUEST, "CONFIG_APPLY_FAILED"),
        msg if msg.ends_with(" not found") => (StatusCode::NOT_FOUND, "PLUGIN_NOT_FOUND"),
        _ => (StatusCode::BAD_REQUEST, "CONFIG_INVALID"),
    };
    let failure = FailureInfo::new(FailureDomain::Configuration, code);
    (status, Json(json!({ "error": code, "failure": failure })))
}

async fn get_plugin_config(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Query(query): Query<PluginConfigQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let cfg = state
        .plugin_manager
        .get_plugin_config_versioned(&id)
        .await
        .map_err(config_error)?;
    if query.versioned {
        Ok(Json(json!(PluginConfigUpdateResponse::from(cfg))))
    } else {
        Ok(Json(cfg.config))
    }
}

async fn update_plugin_config(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Json(req): Json<PluginConfigUpdateRequest>,
) -> Result<Json<PluginConfigUpdateResponse>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let res = state
        .plugin_manager
        .update_plugin_config_checked(&id, req.config, req.expected_revision)
        .await
        .map_err(config_error)?;
    Ok(Json(res.into()))
}

async fn update_plugin_permissions(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Json(req): Json<UpdatePluginPermissionsRequest>,
) -> Result<Json<UpdatePluginPermissionsResponse>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
    let res = state
        .plugin_manager
        .update_plugin_permissions(&id, req.granted_permissions)
        .await
        .map_err(bad_request)?;
    Ok(Json(res.into()))
}

#[derive(Deserialize)]
struct PluginAssetQuery {
    #[serde(default)]
    rev: Option<String>,
}

/// Serve self-contained static UI assets for a plugin.
///
/// External `client_module` `.js`/`.mjs` entrypoints whose plugin is explicitly
/// granted `ui:client_module` are served as ES modules with immutable caching
/// when `?rev=<sha256>` matches the actual content digest. All other plugin
/// assets (including every `sandbox_iframe` asset) strictly receive fail-closed
/// CSP `sandbox allow-scripts`, `nosniff`, and `Cache-Control: no-store`.
async fn serve_plugin_asset(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path((id, path)): Path<(String, String)>,
    Query(query): Query<PluginAssetQuery>,
) -> Response {
    if principal.auth_method == "none" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    match state.plugin_manager.read_plugin_asset_with_meta(&id, &path) {
        Ok(asset) if asset.is_granted_client_module_entry => {
            let rev_matches = query
                .rev
                .as_deref()
                .is_some_and(|r| r == asset.sha256_hex);
            let cache_ctrl = if rev_matches {
                HeaderValue::from_static("public, max-age=31536000, immutable")
            } else {
                HeaderValue::from_static("no-store")
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/javascript; charset=utf-8"),
                )
                .header(
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                )
                .header(header::CACHE_CONTROL, cache_ctrl)
                .body(Body::from(asset.bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Ok(asset) => Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&asset.mime)
                    .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
            )
            .header(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            )
            .header(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; img-src 'self' data: blob:;",
                ),
            )
            .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
            .body(Body::from(asset.bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(err) => (StatusCode::NOT_FOUND, Json(json!({ "error": err }))).into_response(),
    }
}

async fn update_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let task = state
        .plugin_manager
        .enqueue_update(&id)
        .map_err(bad_request)?;
    Ok(Json(task.into()))
}

async fn uninstall_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let task = state
        .plugin_manager
        .enqueue_uninstall(&id)
        .map_err(bad_request)?;
    Ok(Json(task.into()))
}

async fn list_plugin_tasks(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<PluginTaskDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(
        state
            .plugin_manager
            .tasks()
            .list()
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn get_plugin_task(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let task = state.plugin_manager.tasks().get(&id).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("unknown task '{id}'") })),
        )
    })?;
    Ok(Json(task.into()))
}

async fn cancel_plugin_task(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let task = state
        .plugin_manager
        .tasks()
        .cancel(&id)
        .map_err(bad_request)?;
    Ok(Json(task.into()))
}

async fn list_market_indexes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<MarketIndexConfigDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(
        state
            .plugin_manager
            .list_indexes()
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn replace_market_indexes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(next): Json<Vec<MarketIndexConfigDto>>,
) -> Result<Json<Vec<MarketIndexConfigDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let parsed: Result<Vec<_>, _> = next.into_iter().map(TryInto::try_into).collect();
    let saved = state
        .plugin_manager
        .replace_indexes(parsed.map_err(bad_request)?)
        .map_err(bad_request)?;
    Ok(Json(saved.into_iter().map(Into::into).collect()))
}

#[derive(Deserialize)]
struct MarketSearchParams {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    index_id: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    installed_only: Option<bool>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

async fn search_market(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(p): Query<MarketSearchParams>,
) -> Result<Json<MarketSearchResponseDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let query = MarketSearchQuery {
        query: p.q,
        category: p.category,
        kind: p.kind,
        index_id: p.index_id,
        sort: p.sort,
        installed_only: p.installed_only.unwrap_or(false),
        page: p.page.unwrap_or(1),
        page_size: p.page_size.unwrap_or(24),
    };
    Ok(Json(
        state.plugin_manager.search_market(&query).await.into(),
    ))
}

async fn list_market_versions(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<Vec<MarketVersionDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let versions = state
        .plugin_manager
        .market_versions(&id)
        .await
        .map_err(bad_request)?;
    Ok(Json(versions.into_iter().map(Into::into).collect()))
}

async fn list_exemptions(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<CompatibilityExemptionDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(
        state
            .plugin_manager
            .list_exemptions()
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn set_exemption(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<SetExemptionRequest>,
) -> Result<Json<CompatibilityExemptionDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let ex = state
        .plugin_manager
        .set_exemption(
            &req.plugin_id,
            &req.allowed_version,
            req.accept_risk,
            &req.reason,
        )
        .map_err(bad_request)?;
    Ok(Json(ex.into()))
}

async fn revoke_exemption(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let removed = state
        .plugin_manager
        .revoke_exemption(&id)
        .map_err(bad_request)?;
    Ok(Json(json!({ "plugin_id": id, "revoked": removed })))
}

#[derive(Deserialize)]
struct LogParams {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    plugin_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn query_logs(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(p): Query<LogParams>,
) -> Result<Json<Vec<PluginLogEntryDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let entries = state.plugin_manager.query_logs(&PluginLogQuery {
        category: p.category,
        level: p.level,
        plugin_id: p.plugin_id,
        limit: p.limit.unwrap_or(200),
    });
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

async fn clear_logs(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    state.plugin_manager.clear_logs().map_err(bad_request)?;
    Ok(Json(json!({ "cleared": true })))
}

async fn get_diagnostics(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<PluginDiagnosticsDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(state.plugin_manager.diagnostics().await.into()))
}
