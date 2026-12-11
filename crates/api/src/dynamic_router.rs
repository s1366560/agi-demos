//! Dynamic Host route & WebSocket dispatcher for `/api/v1/p/{plugin_id}/*`.
//!
//! Enforces strict namespace isolation, Host authentication, tenant scoping,
//! and plugin-declared RBAC permissions before invoking any plugin handler.

use std::collections::BTreeMap;

use agistack_runtime::{PluginHttpRequest, RouteAuthMode};
use axum::body::Body;
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::state::ApiState;

const MAX_PLUGIN_BODY_BYTES: usize = 32 * 1024 * 1024;

pub async fn dispatch_plugin_root(
    State(state): State<ApiState>,
    Path(plugin_id): Path<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
    body: Body,
) -> Response {
    dispatch_plugin_route_inner(
        state,
        plugin_id,
        "/".to_string(),
        method,
        headers,
        query,
        body,
    )
    .await
}

pub async fn dispatch_plugin_subpath(
    State(state): State<ApiState>,
    Path((plugin_id, rest)): Path<(String, String)>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
    body: Body,
) -> Response {
    let relative = format!("/{}", rest.trim_start_matches('/'));
    dispatch_plugin_route_inner(state, plugin_id, relative, method, headers, query, body).await
}

pub async fn dispatch_plugin_ws(
    ws: WebSocketUpgrade,
    State(state): State<ApiState>,
    Path((plugin_id, rest)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    let relative = format!("/{}", rest.trim_start_matches('/'));
    let full_path = format!("/api/v1/p/{plugin_id}/ws{relative}");
    let Some(matched) = state.ws_registry.match_ws(&plugin_id, &relative) else {
        // Authenticate before revealing plugin/route existence to unauthenticated callers.
        if let Err(resp) = authenticate_for_mode(
            &state,
            &headers,
            &query,
            RouteAuthMode::Required,
            &full_path,
        ) {
            return resp;
        }
        if !state
            .kernel
            .context()
            .plugin_registry()
            .is_active(&plugin_id)
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "plugin_disabled", "plugin_id": plugin_id })),
            )
                .into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no WS route '/api/v1/p/{plugin_id}{relative}'") })),
        )
            .into_response();
    };

    let principal = match authenticate_for_mode(&state, &headers, &query, matched.auth, &full_path)
    {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    if let Some(perm) = &matched.permission {
        if let Err(reason) = state
            .kernel
            .permissions()
            .check_principal_permission(&principal, perm)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "detail": reason })),
            )
                .into_response();
        }
    }

    let handler = matched.handler;
    let params = matched.path_params;
    ws.on_upgrade(move |socket| async move {
        handler(socket, params, principal).await;
    })
    .into_response()
}

async fn dispatch_plugin_route_inner(
    state: ApiState,
    plugin_id: String,
    relative_path: String,
    method: Method,
    headers: HeaderMap,
    query: BTreeMap<String, String>,
    body: Body,
) -> Response {
    let method_str = method.as_str().to_ascii_uppercase();
    let Some(matched) = state
        .kernel
        .routes()
        .match_route(&plugin_id, &method_str, &relative_path)
    else {
        // Authenticate before revealing plugin/route existence to unauthenticated callers.
        if let Err(resp) = authenticate_for_mode(
            &state,
            &headers,
            &query,
            RouteAuthMode::Required,
            &format!("/api/v1/p/{plugin_id}{relative_path}"),
        ) {
            return resp;
        }
        if !state
            .kernel
            .context()
            .plugin_registry()
            .is_active(&plugin_id)
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": "plugin_disabled",
                    "plugin_id": plugin_id,
                    "message": format!("plugin '{plugin_id}' is not active")
                })),
            )
                .into_response();
        }
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "route_not_found",
                "plugin_id": plugin_id,
                "method": method_str,
                "path": relative_path,
            })),
        )
            .into_response();
    };

    let principal = match authenticate_for_mode(
        &state,
        &headers,
        &query,
        matched.info.auth,
        &matched.info.full_path,
    ) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    if let Some(perm) = &matched.info.permission {
        if let Err(reason) = state
            .kernel
            .permissions()
            .check_principal_permission(&principal, perm)
        {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "permission": perm, "detail": reason })),
            )
                .into_response();
        }
    }

    let bytes = match axum::body::to_bytes(body, MAX_PLUGIN_BODY_BYTES).await {
        Ok(b) => b.to_vec(),
        Err(err) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": format!("request body error: {err}") })),
            )
                .into_response();
        }
    };

    let mut header_map = BTreeMap::new();
    for (k, v) in &headers {
        if let Ok(val) = v.to_str() {
            let key = k.as_str().to_ascii_lowercase();
            // Redact raw auth/IPC credentials before passing headers into plugins!
            if matches!(
                key.as_str(),
                "authorization" | "x-agistack-ipc-secret" | "x-api-key" | "cookie"
            ) {
                continue;
            }
            header_map.insert(key, val.to_string());
        }
    }
    let trace_id = headers
        .get("x-trace-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let req = PluginHttpRequest {
        method: method_str,
        plugin_id: plugin_id.clone(),
        relative_path: relative_path.clone(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query,
        headers: header_map,
        body: bytes,
        principal,
        trace_id,
    };

    let resp = (matched.handler)(req).await;
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder().status(status);
    for (k, v) in resp.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            builder = builder.header(name, val);
        }
    }
    builder
        .body(Body::from(resp.body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn authenticate_for_mode(
    state: &ApiState,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
    auth_mode: RouteAuthMode,
    path: &str,
) -> Result<agistack_runtime::PrincipalContext, Response> {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let q_tok = query.get("token").map(String::as_str);

    match state.resolve_principal(auth_hdr, ipc_hdr, api_key_hdr, q_tok, path) {
        Some(principal) => Ok(principal),
        None if auth_mode == RouteAuthMode::Public => {
            Ok(agistack_runtime::PrincipalContext::anonymous("default"))
        }
        None if auth_mode == RouteAuthMode::Optional => {
            Ok(agistack_runtime::PrincipalContext::anonymous("default"))
        }
        None => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response()),
    }
}
