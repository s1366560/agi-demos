//! Host HTTP endpoints for session-scoped dual-plane dynamic plugins (Section 3.6.2).
//!
//! Strictly disabled on the `cloud` profile and guarded by `auth_guard` +
//! `host:plugins:manage` (for approval/denial/disposal) or `host:events:inspect`
//! (for listing and render error reporting).

use agistack_plugins::client_slots::ClientSlotErrorSummary;
use agistack_runtime::{PrincipalContext, HOST_PERM_EVENTS_INSPECT, HOST_PERM_PLUGINS_MANAGE};
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::contracts_dynamic::{SessionPluginDecisionRequest, SessionPluginRenderErrorRequest};
use crate::state::ApiState;

pub fn session_plugin_routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/ui/session-plugins/{session_id}",
            get(list_session_plugins),
        )
        .route(
            "/ui/session-plugins/{session_id}/approve",
            post(approve_session_plugin),
        )
        .route(
            "/ui/session-plugins/{session_id}/deny",
            post(deny_session_plugin),
        )
        .route(
            "/ui/session-plugins/{session_id}/render-error",
            post(report_session_plugin_render_error),
        )
        .route(
            "/ui/session-plugins/{session_id}/dispose",
            post(dispose_session_plugins),
        )
}

fn ensure_non_cloud(state: &ApiState) -> Result<(), (StatusCode, Json<Value>)> {
    if state
        .plugin_manager
        .profile_name()
        .eq_ignore_ascii_case("cloud")
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "session dynamic plugins are disabled on the cloud profile"
            })),
        ));
    }
    Ok(())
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

async fn list_session_plugins(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    ensure_non_cloud(&state)?;
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let items = state
        .plugin_manager
        .session_plugins()
        .list(&principal.tenant_id, &session_id);
    Ok(Json(json!({ "session_id": session_id, "plugins": items })))
}

async fn approve_session_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(session_id): Path<String>,
    Json(req): Json<SessionPluginDecisionRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    ensure_non_cloud(&state)?;
    require_perm(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let view = state
        .plugin_manager
        .session_plugins()
        .approve(
            state.plugin_manager.kernel(),
            state.plugin_manager.ptc(),
            &principal.tenant_id,
            &session_id,
            &req.plugin_id,
            &req.rev,
        )
        .await
        .map_err(|detail| (StatusCode::BAD_REQUEST, Json(json!({ "error": detail }))))?;
    Ok(Json(
        serde_json::to_value(view).unwrap_or_else(|_| json!({})),
    ))
}

async fn deny_session_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(session_id): Path<String>,
    Json(req): Json<SessionPluginDecisionRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    ensure_non_cloud(&state)?;
    require_perm(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let view = state
        .plugin_manager
        .session_plugins()
        .deny(
            state.plugin_manager.kernel(),
            &principal.tenant_id,
            &session_id,
            &req.plugin_id,
            &req.rev,
            req.reason,
        )
        .await
        .map_err(|detail| (StatusCode::BAD_REQUEST, Json(json!({ "error": detail }))))?;
    Ok(Json(
        serde_json::to_value(view).unwrap_or_else(|_| json!({})),
    ))
}

async fn report_session_plugin_render_error(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(session_id): Path<String>,
    Json(req): Json<SessionPluginRenderErrorRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    ensure_non_cloud(&state)?;
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let err = ClientSlotErrorSummary {
        slot: req.error.slot,
        entry_id: req.error.entry_id,
        plugin_id: req.error.plugin_id,
        rev: req.error.rev,
        session_id: req.error.session_id.or_else(|| Some(session_id.clone())),
        error_name: req.error.error_name,
        message: req.error.message,
        timestamp_ms: req.error.timestamp_ms,
    };
    state
        .plugin_manager
        .session_plugins()
        .record_render_error(&principal.tenant_id, &session_id, err)
        .map_err(|detail| (StatusCode::BAD_REQUEST, Json(json!({ "error": detail }))))?;
    Ok(Json(json!({ "recorded": true, "session_id": session_id })))
}

async fn dispose_session_plugins(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    ensure_non_cloud(&state)?;
    require_perm(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let count = state
        .plugin_manager
        .session_plugins()
        .dispose_session(
            state.plugin_manager.kernel(),
            &principal.tenant_id,
            &session_id,
        )
        .await;
    Ok(Json(
        json!({ "session_id": session_id, "disposed_count": count }),
    ))
}
