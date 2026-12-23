//! Host Plugin Lifecycle, Market Hub, Permissions, and Sandboxed UI Asset routes
//! mounted strictly under `/api/v1/plugins/*`.

use agistack_plugins::PluginLogQuery;
use agistack_runtime::{
    PrincipalContext, HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_INSPECT,
    HOST_PERM_PLUGINS_MANAGE,
};
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts_host::{
    format_ui_slot, UpdatePluginPermissionsRequest, UpdatePluginPermissionsResponse,
};
use crate::contracts_plugins::{
    CompatibilityExemptionDto, PluginBatchToggleRequest, PluginConfigPatchRequest,
    PluginConfigUpdateRequest, PluginConfigUpdateResponse, PluginDiagnosticsDto, PluginInspectDto,
    PluginInspectRequest, PluginInstallRequestDto, PluginLogEntryDto, PluginOverviewDto,
    PluginPatchRevision, PluginRowInsertRequest, PluginRowRemoveQuery, PluginTaskDto,
    PluginToggleRequest, PluginToggleResponse, SetExemptionRequest,
};
use crate::contracts_profile::PluginProfilePatchRequest;
use crate::state::ApiState;

#[path = "routes_plugins_market.rs"]
mod market;

pub(crate) const PATCH_REVISION_HEADER: &str = "x-agistack-patch-revision";
const PATCH_CONFLICT: &str = "plugin_manager/revision_conflict";

// Keep the legacy response shapes, including a plain config object on unversioned GET.
fn patch_snapshot(revision: u64, body: impl serde::Serialize) -> Response {
    (
        [(PATCH_REVISION_HEADER, HeaderValue::from(revision))],
        Json(body),
    )
        .into_response()
}

pub fn plugin_api_routes() -> Router<ApiState> {
    Router::new()
        .route("/plugins", get(list_plugins_overview))
        .route("/plugins/bootstrap", get(market::get_bootstrap_status))
        .route("/plugins/bootstrap/retry", post(market::retry_bootstrap))
        .route("/plugins/inspect", post(inspect_plugin))
        .route("/plugins/install", post(install_plugin))
        .route("/plugins/install/batch", post(market::install_plugin_batch))
        .route("/plugins/updates", get(market::check_plugin_updates))
        .route(
            "/plugins/updates/preview",
            post(market::preview_plugin_updates),
        )
        .route("/plugins/updates/apply", post(market::apply_plugin_updates))
        .route(
            "/plugins/publishers",
            get(market::list_trusted_publishers).post(market::add_trusted_publisher),
        )
        .route(
            "/plugins/publishers/{key_id}",
            delete(market::remove_trusted_publisher),
        )
        .route("/plugins/tasks", get(list_plugin_tasks))
        .route("/plugins/tasks/{id}", get(get_plugin_task))
        .route("/plugins/tasks/{id}/cancel", post(cancel_plugin_task))
        .route(
            "/plugins/market/indexes",
            get(market::list_market_indexes).put(market::replace_market_indexes),
        )
        .route(
            "/plugins/market/indexes/refresh",
            post(market::refresh_market_indexes),
        )
        .route("/plugins/market/packs", get(market::list_market_packs))
        .route("/plugins/market/plan", post(market::plan_market_install))
        .route("/plugins/market/search", get(market::search_market))
        .route(
            "/plugins/market/{id}/versions",
            get(market::list_market_versions),
        )
        .route(
            "/plugins/exemptions",
            get(list_exemptions).post(set_exemption),
        )
        .route("/plugins/exemptions/{id}", delete(revoke_exemption))
        .route("/plugins/logs", get(query_logs).delete(clear_logs))
        .route("/plugins/diagnostics", get(get_diagnostics))
        .route("/plugins/batch/toggle", post(toggle_plugins))
        .route("/plugins/batch/patch", post(patch_profile))
        .route("/plugins/rows", post(insert_plugin_row))
        .route("/plugins/rows/{row_id}", delete(remove_plugin_row))
        .route("/plugins/{id}/toggle", post(toggle_plugin))
        .route(
            "/plugins/{id}/config",
            get(get_plugin_config)
                .put(update_plugin_config)
                .patch(patch_plugin_config),
        )
        .route("/plugins/{id}/permissions", put(update_plugin_permissions))
        .route("/plugins/{id}/asset-ticket", post(mint_plugin_asset_ticket))
        .route("/plugins/{id}/update", post(market::update_plugin))
        .route("/plugins/{id}/release", get(market::release))
        .route(
            "/plugins/{id}/rollback/{revision}",
            get(market::rollback_review).post(market::rollback),
        )
        .route("/plugins/{id}", delete(uninstall_plugin))
}

/// Plugin static UI asset route mounted outside `auth_guard` so browser `<iframe src>`
/// navigations can authenticate with a short-lived HttpOnly plugin-scoped cookie ticket
/// while header-authenticated callers (Bearer / API key / IPC) continue to work unchanged.
pub fn plugin_asset_routes() -> Router<ApiState> {
    Router::new().route(
        "/api/v1/plugins/{id}/assets/{*path}",
        get(serve_plugin_asset),
    )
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

pub(crate) fn require_plugin_admin(
    state: &ApiState,
    principal: &PrincipalContext,
    perm: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    require_superadmin(principal)?;
    require_perm(state, principal, perm)
}

pub(super) fn bad_request(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
}

async fn list_plugins_overview(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let pm = &state.plugin_manager;
    let (plugins, revision) = pm.list_plugins_versioned().await.map_err(config_error)?;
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
    Ok(patch_snapshot(
        revision,
        PluginOverviewDto {
            plugins: plugins.into_iter().map(Into::into).collect(),
            tasks,
            pending_restarts,
            active_ui_slots,
            dependency_edges,
        },
    ))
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
    Json(mut req): Json<PluginInstallRequestDto>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let expected_sha256 = req.expected_sha256.take();
    let migration = req.session_document_migration.take();
    let ui = req.ui_module_migration.take();
    let allow_notifications = req.allow_notifications.take();
    if migration.is_some() || ui.is_some() || allow_notifications.is_some() {
        require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
    }
    let task = state
        .plugin_manager
        .enqueue_install_with_notifications(
            req.into(),
            expected_sha256,
            migration,
            ui,
            allow_notifications,
        )
        .map_err(bad_request)?;
    Ok(Json(task.into()))
}

async fn insert_plugin_row(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginRowInsertRequest>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let revision = state
        .plugin_manager
        .insert_plugin_row_at_revision(&req.plugin_id, &req.row_id, req.expected_patch_revision)
        .await
        .map_err(lifecycle_error)?;
    Ok(patch_snapshot(revision, PluginPatchRevision { revision }))
}

async fn remove_plugin_row(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(row_id): Path<String>,
    Query(query): Query<PluginRowRemoveQuery>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let revision = state
        .plugin_manager
        .remove_plugin_row_at_revision(&row_id, query.expected_patch_revision)
        .await
        .map_err(lifecycle_error)?;
    Ok(patch_snapshot(revision, PluginPatchRevision { revision }))
}

async fn patch_profile(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginProfilePatchRequest>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    if req
        .changes
        .iter()
        .any(|row| row.granted_permissions.is_some())
    {
        require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
    }
    let changes = req.changes.into_iter().map(Into::into).collect();
    let revision = state
        .plugin_manager
        .apply_profile_patch_at_revision(changes, req.expected_patch_revision)
        .await
        .map_err(lifecycle_error)?;
    Ok(patch_snapshot(revision, PluginPatchRevision { revision }))
}

async fn toggle_plugins(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginBatchToggleRequest>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let changes = req
        .changes
        .into_iter()
        .map(|row| (row.row_id, row.enabled))
        .collect();
    let revision = state
        .plugin_manager
        .toggle_plugins_at_revision(changes, req.expected_patch_revision)
        .await
        .map_err(lifecycle_error)?;
    Ok(patch_snapshot(revision, PluginPatchRevision { revision }))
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
        .toggle_plugin_at_revision(&id, req.enabled, req.cascade, req.expected_patch_revision)
        .await
        .map_err(lifecycle_error)?;
    Ok(Json(res.into()))
}

#[derive(Deserialize)]
struct PluginConfigQuery {
    #[serde(default)]
    versioned: bool,
}

fn lifecycle_error(message: String) -> (StatusCode, Json<Value>) {
    match message.as_str() {
        "plugin_manager/row_conflict" => (StatusCode::CONFLICT, Json(json!({"error":message}))),
        PATCH_CONFLICT
        | "CONFIG_SAVE_FAILED"
        | "CONFIG_RECOVERY_PENDING"
        | "CONFIG_VAULT_ERROR"
        | "CONFIG_CONFLICT"
        | "CONFIG_APPLY_FAILED" => config_error(message),
        _ => bad_request(message),
    }
}

fn config_error(message: String) -> (StatusCode, Json<Value>) {
    use agistack_contracts::recovery::{FailureDomain, FailureInfo};
    if message == PATCH_CONFLICT {
        let failure = FailureInfo::new(FailureDomain::Configuration, "PATCH_REVISION_CONFLICT");
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": PATCH_CONFLICT, "failure": failure })),
        );
    }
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
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let (cfg, revision) = state
        .plugin_manager
        .get_plugin_config_with_patch_revision(&id)
        .await
        .map_err(config_error)?;
    if query.versioned {
        Ok(patch_snapshot(
            revision,
            PluginConfigUpdateResponse::from(cfg),
        ))
    } else {
        Ok(patch_snapshot(revision, cfg.config))
    }
}

async fn update_plugin_config(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Json(req): Json<PluginConfigUpdateRequest>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let res = state
        .plugin_manager
        .update_plugin_config_at_revision(
            &id,
            req.config,
            req.expected_revision,
            req.expected_patch_revision,
        )
        .await
        .map_err(config_error)?;
    Ok(config_updated(res.into(), req.expected_patch_revision))
}

async fn patch_plugin_config(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    Json(req): Json<PluginConfigPatchRequest>,
) -> Result<Response, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let result = state
        .plugin_manager
        .patch_plugin_config(
            &id,
            req.changes,
            req.expected_revision,
            req.expected_patch_revision,
        )
        .await
        .map_err(config_error)?;
    Ok(config_updated(result.into(), req.expected_patch_revision))
}

fn config_updated(result: PluginConfigUpdateResponse, previous: Option<u64>) -> Response {
    // begin_patch commits exactly the successor of the expected profile revision.
    // A second read could observe a later transaction.
    match previous.and_then(|revision| revision.checked_add(1)) {
        Some(revision) => patch_snapshot(revision, result),
        None => Json(result).into_response(),
    }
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
        .update_plugin_permissions_at_revision(
            &id,
            req.granted_permissions,
            req.expected_patch_revision,
        )
        .await
        .map_err(lifecycle_error)?;
    Ok(Json(res.into()))
}

#[derive(Deserialize)]
struct PluginAssetQuery {
    #[serde(default)]
    rev: Option<String>,
}

async fn mint_plugin_asset_ticket(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if principal.auth_method == "none" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    }
    if !agistack_runtime::is_valid_plugin_id(&id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid plugin id" })),
        )
            .into_response();
    }
    let active = state
        .kernel
        .active_manifests()
        .iter()
        .any(|manifest| manifest.id == id);
    if !active {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("plugin '{id}' is not active") })),
        )
            .into_response();
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if principal.auth_method == "jwt" {
        match crate::client_tickets::issue_sandbox_asset(&state, &headers, &id) {
            Ok(cookie) => {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            Err(status) => {
                return (
                    status,
                    Json(json!({ "error": "missing or invalid credentials" })),
                )
                    .into_response();
            }
        }
    }
    response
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
    headers: HeaderMap,
    Path((id, path)): Path<(String, String)>,
    Query(query): Query<PluginAssetQuery>,
) -> Response {
    if let Err(status) = crate::client_tickets::resolve_sandbox_asset(&state, &headers, &id) {
        return (
            status,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    }
    match state.plugin_manager.read_plugin_asset_with_meta(&id, &path) {
        Ok(asset) if asset.is_granted_client_module_entry => {
            let rev_matches = query.rev.as_deref().is_some_and(|rev| {
                rev == asset.sha256_hex || state.plugin_manager.client_modules(&id)
                    .is_some_and(|modules|modules.revision==rev)
            });
            let cache_ctrl = if rev_matches {
                HeaderValue::from_static("private, max-age=31536000, immutable")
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
