//! Dynamic Host route & WebSocket dispatcher for `/api/v1/p/{plugin_id}/*`.
//!
//! Enforces strict namespace isolation, Host authentication, tenant scoping,
//! and plugin-declared RBAC permissions before invoking any plugin handler.

use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_runtime::{
    ws_channel_pair, ExecutionBinding, MatchedWsRoute, PluginHttpRequest, PluginWsSession,
    RouteAuthMode, ScopePath, ScopedWsPort, WsFrame, WsSink, WsStream, DEFAULT_WS_CHANNEL_CAPACITY,
};
use axum::body::Body;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{SinkExt, StreamExt};
use serde_json::json;

use crate::state::{ApiState, WsAuthOutcome};

const MAX_PLUGIN_BODY_BYTES: usize = 32 * 1024 * 1024;

enum ActivationResolution {
    Active(Option<agistack_runtime::SessionInvocation>),
    Stale,
}

fn resolve_activation(
    state: &ApiState,
    id: &str,
    principal: &agistack_runtime::PrincipalContext,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
    session_id: Option<&str>,
    require_session_binding: bool,
) -> ActivationResolution {
    let expected = query.get("__agistack_generation");
    let header = "x-agistack-plugin-generation";
    if let Some(key) = query.get("__agistack_lease") {
        // Media elements cannot attach the SDK request headers. A lease
        // never authenticates the caller or grants access to a session.
        if headers.contains_key("x-agistack-ui-lease")
            || headers.contains_key(header)
            || !state.plugin_manager.stream_ui(id)
        {
            return ActivationResolution::Stale;
        }
        let (Some(generation), Ok(owner)) = (
            expected,
            crate::client_tickets::lease_owner(state, principal, headers),
        ) else {
            return ActivationResolution::Stale;
        };
        return match state
            .plugin_manager
            .resolve_active_ui_lease(&owner, key, id, generation, None)
        {
            Some(_) => ActivationResolution::Active(None),
            None => ActivationResolution::Stale,
        };
    }
    if let Some(lease) = headers.get("x-agistack-ui-lease") {
        let (Some(key), Some(generation), Ok(owner)) = (
            lease.to_str().ok(),
            headers.get(header).and_then(|h| h.to_str().ok()),
            crate::client_tickets::lease_owner(state, principal, headers),
        ) else {
            return ActivationResolution::Stale;
        };
        if headers.get_all("x-agistack-ui-lease").iter().count() != 1
            || headers.get_all(header).iter().count() != 1
            || expected.is_some_and(|value| value != generation)
        {
            return ActivationResolution::Stale;
        }
        let Some(resolved) = state
            .plugin_manager
            .resolve_active_ui_lease(&owner, key, id, generation, session_id)
        else {
            return ActivationResolution::Stale;
        };
        if require_session_binding && resolved.session_invocation.is_none() {
            return ActivationResolution::Stale;
        }
        return ActivationResolution::Active(resolved.session_invocation);
    }
    if !headers.contains_key(header) && expected.is_none() {
        return ActivationResolution::Active(None);
    }
    let Some(current) = crate::plugin_events::generation(state, id) else {
        return ActivationResolution::Stale;
    };
    let stale = expected.is_some_and(|v| v != &current)
        || headers
            .get_all(header)
            .iter()
            .any(|v| v.as_bytes() != current.as_bytes());
    if stale {
        ActivationResolution::Stale
    } else {
        ActivationResolution::Active(None)
    }
}

/// SDK requests include the activation seen in their UI snapshot. This is an
/// optional version precondition for general clients, never an access grant.
/// Browser WS and media elements cannot set custom headers.
pub(crate) fn stale_activation(
    state: &ApiState,
    id: &str,
    principal: &agistack_runtime::PrincipalContext,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
) -> bool {
    matches!(
        resolve_activation(state, id, principal, headers, query, None, false),
        ActivationResolution::Stale
    )
}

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

    // 1. Primary path: wasm32-clean `ScopedWsPort` (`HostKernel::ws_routes`).
    if let Some(matched) = state.kernel.ws_routes().match_ws(&plugin_id, &relative) {
        let principal =
            match authenticate_ws_for_mode(&state, &headers, &query, matched.info.auth, &full_path)
            {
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
                    Json(json!({ "error": "forbidden", "detail": reason })),
                )
                    .into_response();
            }
        }
        if matched.info.auth != RouteAuthMode::Public {
            if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
                return resp;
            }
        }
        let Ok(binding) = state
            .kernel
            .events()
            .bind_execution(&ScopePath::Global, &principal)
        else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let unchanged = binding
            .run(async {
                state
                    .kernel
                    .ws_routes()
                    .match_ws(&plugin_id, &relative)
                    .is_some_and(|current| {
                        current.info == matched.info
                            && Arc::ptr_eq(&current.handler, &matched.handler)
                    })
            })
            .await;
        if !unchanged || stale_activation(&state, &plugin_id, &principal, &headers, &query) {
            return StatusCode::CONFLICT.into_response();
        }
        let sanitized_query = sanitize_query_params(query);
        let metrics = Arc::clone(&state.metrics);
        return ws
            .on_upgrade(move |socket| async move {
                let _ws_guard = metrics.track_ws_connection();
                bridge_axum_socket_to_scoped_ws(
                    socket,
                    plugin_id,
                    relative,
                    matched,
                    sanitized_query,
                    principal,
                    binding,
                )
                .await;
            })
            .into_response();
    }

    // 2. Fallback path: legacy Axum `HostWsRegistry` (retained strictly for existing API tests).
    let Some(matched) = state.ws_registry.match_ws(&plugin_id, &relative) else {
        // Authenticate before revealing plugin/route existence to unauthenticated callers.
        if let Err(resp) = authenticate_ws_for_mode(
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

    let principal =
        match authenticate_ws_for_mode(&state, &headers, &query, matched.auth, &full_path) {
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

    if matched.auth != RouteAuthMode::Public {
        if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
            return resp;
        }
    }

    let Ok(binding) = state
        .kernel
        .events()
        .bind_execution(&ScopePath::Global, &principal)
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if !state
        .ws_registry
        .match_ws(&plugin_id, &relative)
        .is_some_and(|current| {
            Arc::ptr_eq(&current.handler, &matched.handler)
                && current.auth == matched.auth
                && current.permission == matched.permission
        })
        || stale_activation(&state, &plugin_id, &principal, &headers, &query)
    {
        return StatusCode::CONFLICT.into_response();
    }
    let handler = matched.handler;
    let params = matched.path_params;
    let metrics = Arc::clone(&state.metrics);
    ws.on_upgrade(move |socket| async move {
        let _ws_guard = metrics.track_ws_connection();
        binding
            .run(async move { handler(socket, params, principal).await })
            .await;
    })
    .into_response()
}

async fn bridge_axum_socket_to_scoped_ws(
    socket: WebSocket,
    plugin_id: String,
    relative_path: String,
    matched: MatchedWsRoute,
    query: BTreeMap<String, String>,
    principal: agistack_runtime::PrincipalContext,
    binding: ExecutionBinding,
) {
    let ((mut transport_sink, mut transport_stream), (plugin_sink, plugin_stream)) =
        ws_channel_pair(DEFAULT_WS_CHANNEL_CAPACITY);
    let session = PluginWsSession {
        plugin_id,
        relative_path,
        path_params: matched.path_params,
        query,
        principal,
        stream: Box::new(plugin_stream),
        sink: Box::new(plugin_sink),
    };
    let plugin_task = tokio::spawn(async move {
        binding
            .run(async move { (matched.handler)(session).await })
            .await;
    });

    let (mut axum_tx, mut axum_rx) = socket.split();
    let mut outbound = tokio::spawn(async move {
        while let Some(frame) = transport_stream.next_frame().await {
            let msg = match frame {
                WsFrame::Text(txt) => AxumWsMessage::Text(txt.into()),
                WsFrame::Binary(bin) => AxumWsMessage::Binary(bin.into()),
                WsFrame::Close => {
                    let _ = axum_tx.send(AxumWsMessage::Close(None)).await;
                    break;
                }
            };
            if axum_tx.send(msg).await.is_err() {
                break;
            }
        }
    });

    let mut inbound = tokio::spawn(async move {
        while let Some(Ok(msg)) = axum_rx.next().await {
            let frame = match msg {
                AxumWsMessage::Text(txt) => WsFrame::Text(txt.to_string()),
                AxumWsMessage::Binary(bin) => WsFrame::Binary(bin.to_vec()),
                AxumWsMessage::Close(_) => {
                    let _ = transport_sink.send_frame(WsFrame::Close).await;
                    break;
                }
                AxumWsMessage::Ping(_) | AxumWsMessage::Pong(_) => continue,
            };
            if transport_sink.send_frame(frame).await.is_err() {
                break;
            }
        }
        let _ = transport_sink.close().await;
    });

    tokio::select! {
        _ = &mut outbound => {
            inbound.abort();
            let _ = inbound.await;
        }
        _ = &mut inbound => {
            outbound.abort();
            let _ = outbound.await;
        }
    }
    let _ = plugin_task.await;
}

fn sanitize_query_params(query: BTreeMap<String, String>) -> BTreeMap<String, String> {
    query
        .into_iter()
        .filter(|(k, _)| {
            !matches!(
                k.to_ascii_lowercase().as_str(),
                "ticket"
                    | "token"
                    | "api_key"
                    | "access_token"
                    | "__agistack_generation"
                    | "__agistack_lease"
            )
        })
        .collect()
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
        if let Err(resp) = authenticate_http_for_mode(
            &state,
            &headers,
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

    let principal = match authenticate_http_for_mode(
        &state,
        &headers,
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

    if crate::governance::requires_cloud_platform_superadmin(
        state.require_auth,
        &plugin_id,
        &method_str,
        &relative_path,
    ) && !principal.is_platform_superadmin()
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "message": "global cloud-sandbox provider configuration requires platform superadmin"
            })),
        )
            .into_response();
    }

    if matched.info.auth != RouteAuthMode::Public {
        if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
            return resp;
        }
    }

    // The first match determined authentication. Admit the authenticated
    // principal before reading the body and resolve again inside its binding.
    let Ok(binding) = state
        .kernel
        .events()
        .bind_execution(&ScopePath::Global, &principal)
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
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

    if !state.has_current_membership(&principal) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let unchanged = binding
        .run(async {
            state
                .kernel
                .routes()
                .match_route(&plugin_id, &method_str, &relative_path)
                .is_some_and(|current| {
                    current.info == matched.info && Arc::ptr_eq(&current.handler, &matched.handler)
                })
        })
        .await;
    let require_session =
        state.plugin_manager.session_ui(&plugin_id) && headers.contains_key("x-agistack-ui-lease");
    let session = match resolve_activation(
        &state,
        &plugin_id,
        &principal,
        &headers,
        &query,
        matched.path_params.get("id").map(String::as_str),
        require_session,
    ) {
        ActivationResolution::Active(session) if unchanged => session,
        _ => return StatusCode::CONFLICT.into_response(),
    };
    let mut turn_lease: Option<crate::governance::TurnReservationLease> = None;
    if state.require_auth
        && matched.info.auth != RouteAuthMode::Public
        && crate::governance::is_turn_admission_route(&plugin_id, &method_str, &relative_path)
    {
        if let Some(ref guard) = state.governance_guard {
            let idem = format!("turn_{}", uuid::Uuid::new_v4().simple());
            match guard
                .reserve_concurrent_turn(&principal.tenant_id, &relative_path, &idem)
                .await
            {
                Ok(res_id) => {
                    turn_lease = Some(crate::governance::TurnReservationLease::new(
                        Arc::clone(guard),
                        res_id,
                    ));
                }
                Err(denial) => return crate::governance::denial_to_response(denial),
            }
        }
    }
    let mut header_map = BTreeMap::new();
    for (k, v) in &headers {
        if let Ok(val) = v.to_str() {
            let key = k.as_str().to_ascii_lowercase();
            // Redact raw auth/IPC credentials before passing headers into plugins!
            if matches!(
                key.as_str(),
                "authorization"
                    | "x-agistack-ipc-secret"
                    | "x-api-key"
                    | "cookie"
                    | "x-agistack-plugin-generation"
                    | "x-agistack-ui-lease"
            ) {
                continue;
            }
            header_map.insert(key, val.to_string());
        }
    }
    let sanitized_query = sanitize_query_params(query);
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
        query: sanitized_query,
        headers: header_map,
        body: bytes,
        principal,
        trace_id,
    };

    let response = binding.run(async { (matched.handler)(req).await });
    let resp = if let Some(session) = session {
        session.run(response).await
    } else {
        response.await
    };
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let is_stream = resp.body.is_stream();
    if status.is_success() {
        let sse = resp.headers.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("content-type")
                && value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        });
        let valid = match matched.info.response_mode {
            agistack_runtime::RouteResponseMode::Unary => !is_stream && !sse,
            agistack_runtime::RouteResponseMode::SseStream => is_stream && sse,
            agistack_runtime::RouteResponseMode::DuplexWs => false,
        };
        if !valid {
            if let Some(lease) = turn_lease.take() {
                lease.release().await;
            }
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":"plugin response mode mismatch"})),
            )
                .into_response();
        }
    }
    let mut builder = Response::builder().status(status);
    for (k, v) in resp.headers {
        if is_stream
            && matches!(
                k.to_ascii_lowercase().as_str(),
                "content-length" | "transfer-encoding" | "connection"
            )
        {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            builder = builder.header(name, val);
        }
    }
    let body = match resp.body {
        agistack_runtime::PluginHttpBody::Bytes(bytes) => {
            if let Some(lease) = turn_lease.take() {
                lease.release().await;
            }
            Body::from(bytes)
        }
        agistack_runtime::PluginHttpBody::Stream(stream) => {
            let held_lease = turn_lease.take();
            Body::from_stream(stream.map(move |r| {
                let _hold = &held_lease;
                r.map(axum::body::Bytes::from)
                    .map_err(std::io::Error::other)
            }))
        }
    };
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Authenticate regular plugin HTTP routes via headers ONLY (never accepts `?token=`
/// and never accepts or consumes `?ticket=`).
fn authenticate_http_for_mode(
    state: &ApiState,
    headers: &HeaderMap,
    auth_mode: RouteAuthMode,
    path: &str,
) -> Result<agistack_runtime::PrincipalContext, Response> {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());

    match state.resolve_principal(auth_hdr, ipc_hdr, api_key_hdr, path) {
        Some(principal) => Ok(principal),
        None if matches!(auth_mode, RouteAuthMode::Public | RouteAuthMode::Optional) => {
            Ok(agistack_runtime::PrincipalContext::anonymous("default"))
        }
        None => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response()),
    }
}

/// Authenticate plugin WebSocket upgrades via one-time `?ticket=` or standard auth headers.
///
/// Fail-closed: an invalid, empty, expired, or replayed `?ticket=` ALWAYS yields `401`
/// even on `RouteAuthMode::Public` or `RouteAuthMode::Optional` routes.
fn authenticate_ws_for_mode(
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
    let q_ticket = query.get("ticket").map(String::as_str);

    match state.resolve_ws_principal(auth_hdr, ipc_hdr, api_key_hdr, q_ticket, path) {
        WsAuthOutcome::Authenticated(principal) => Ok(principal),
        WsAuthOutcome::InvalidTicket => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response()),
        WsAuthOutcome::Unauthenticated
            if matches!(auth_mode, RouteAuthMode::Public | RouteAuthMode::Optional) =>
        {
            Ok(agistack_runtime::PrincipalContext::anonymous("default"))
        }
        WsAuthOutcome::Unauthenticated => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response()),
    }
}
