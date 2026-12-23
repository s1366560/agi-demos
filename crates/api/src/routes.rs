//! Pure Zero-Privilege Host Axum HTTP + WebSocket transport router.
//!
//! Host owns strictly system routes (`/health`, `/api/v1/profile`, `/api/v1/ws`,
//! `/api/v1/ws/ticket`, `/api/v1/auth/*`, `/api/v1/tenants/*`, `/api/v1/users/*`,
//! `/api/v1/permissions/*`, `/api/v1/plugins/*`, `/api/v1/events/*`, `/api/v1/routes`,
//! `/api/v1/ui/assembly`) plus the dynamic isolated plugin router `/api/v1/p/{plugin_id}/*`.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::json;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use crate::contracts_host::HealthResponse;
use crate::dynamic_router::{dispatch_plugin_root, dispatch_plugin_subpath, dispatch_plugin_ws};
use crate::routes_events_sse::stream_events;
use crate::routes_host_admin::host_admin_routes;
use crate::routes_plugins::{plugin_api_routes, plugin_asset_routes, PATCH_REVISION_HEADER};
use crate::state::ApiState;
use crate::ws::{mint_ws_ticket, ws_handler};

pub fn build_router(state: ApiState, static_web_dir: Option<std::path::PathBuf>) -> Router {
    if state
        .device_revoke_hook_attached
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let identity = Arc::clone(&state.identity);
        state.kernel.events().subscribe_host_hook(
            "cloud_edge.device.changed",
            Arc::new(move |env| {
                let identity = Arc::clone(&identity);
                Box::pin(async move {
                    if env.source_plugin != "agistack.cloud-edge" {
                        return;
                    }
                    let is_forgotten = env
                        .payload
                        .get("action")
                        .and_then(serde_json::Value::as_str)
                        == Some("forgotten");
                    if !is_forgotten {
                        return;
                    }
                    let Some(device_id) = env
                        .payload
                        .get("device_id")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        return;
                    };
                    if let Err(err) =
                        identity.revoke_device_tokens(&env.tenant_id, &env.user_id, device_id)
                    {
                        tracing::warn!(
                            tenant = %env.tenant_id,
                            user = %env.user_id,
                            device_id = %device_id,
                            error = %err,
                            "failed to revoke device tokens after device forget"
                        );
                    }
                })
            }),
            state.kernel.context().effects(),
        );
    }

    let host_api_routes = Router::new()
        .route("/profile", get(get_profile))
        .route("/ws/ticket", post(mint_ws_ticket))
        .route("/ui/boot-graph", get(crate::client_assets::boot_graph))
        .merge(crate::client_leases::routes())
        .merge(host_admin_routes())
        .merge(plugin_api_routes())
        .merge(crate::routes_session_plugins::session_plugin_routes())
        .layer(middleware::from_fn_with_state(state.clone(), auth_guard));

    let cors = build_cors_layer(&state.cors_origins);

    let mut router = Router::new()
        .route("/health", get(health))
        .route("/ready", get(crate::metrics::ready_handler))
        .merge(crate::client_assets::resource_routes())
        .merge(crate::client_leases::resource_routes())
        .merge(plugin_asset_routes())
        .route("/api/v1/ws", get(ws_handler))
        .route("/api/v1/events/stream", get(stream_events))
        .route("/api/v1/ui/stream", get(stream_events))
        .route(
            "/api/v1/p/{plugin_id}/events/stream",
            get(crate::plugin_events::stream),
        )
        // Dynamic isolated plugin WebSocket upgrades (WS routes end with `/ws`) and HTTP dispatch.
        .route("/api/v1/p/{plugin_id}/ws/{*rest}", get(dispatch_plugin_ws))
        .route("/api/v1/p/{plugin_id}", any(dispatch_plugin_root))
        .route(
            "/api/v1/p/{plugin_id}/{*rest}",
            any(dispatch_plugin_subpath),
        )
        .nest("/api/v1", host_api_routes)
        .layer(middleware::from_fn_with_state(state.clone(), trace_layer))
        .layer(cors)
        .with_state(state);

    if let Some(dir) = static_web_dir {
        let index = dir.join("index.html");
        let web = Router::new()
            .fallback_service(ServeDir::new(dir).not_found_service(ServeFile::new(index)))
            .layer(middleware::map_response(spa_script_policy));
        router = router.merge(web);
    }

    router
}

/// Only transform HTML from the static Web distribution. Plugin assets have their own policies.
async fn spa_script_policy(mut response: Response) -> Result<Response, StatusCode> {
    const MARKER: &str = "__AGISTACK_CSP_NONCE__";
    // Only the public SPA distribution is served here. The frame's opaque
    // origin needs CORS for static ESM imports, never for API or plugin data.
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|mime| {
            mime.as_bytes().starts_with(b"text/javascript")
                || mime.as_bytes().starts_with(b"application/javascript")
                || mime.as_bytes().starts_with(b"text/css")
        })
    {
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("null"),
        );
    }
    if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_none_or(|value| value != "text/html")
    {
        return Ok(response);
    }
    // A fragment of the template cannot be bound to a fresh per-document nonce.
    if response.headers().contains_key(header::CONTENT_RANGE) {
        return Err(StatusCode::RANGE_NOT_SATISFIABLE);
    }
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    // Leave older distributions without Vite's nonce template intact.
    let Ok(template) = std::str::from_utf8(&bytes) else {
        return Ok(Response::from_parts(parts, Body::from(bytes)));
    };
    if !template.is_empty() && !template.contains(MARKER) {
        return Ok(Response::from_parts(parts, Body::from(bytes)));
    }
    // 16 bytes encode to 22 URL-safe characters, the same width as MARKER.
    // Keep ServeDir's Content-Length, including on bodyless HEAD responses.
    let nonce = agistack_vault_auth::secrets::try_generate_urlsafe_token(16)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let policy = if template.contains(r#"<meta name="agistack-plugin-frame" content="1""#) {
        // Chromium requires allow-forms to dispatch React submit events. Keep
        // all native submissions blocked independently by form-action.
        format!("sandbox allow-scripts allow-forms; default-src 'none'; script-src 'self' 'nonce-{nonce}' blob:; style-src 'self' 'unsafe-inline'; img-src data: blob:; worker-src blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'")
    } else {
        format!("script-src 'self' 'nonce-{nonce}'; object-src 'none'; base-uri 'none'")
    };
    let headers = &mut parts.headers;
    headers.remove(header::LAST_MODIFIED);
    headers.remove(header::ACCEPT_RANGES);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    Ok(Response::from_parts(
        parts,
        Body::from(template.replace(MARKER, &nonce)),
    ))
}

fn build_cors_layer(origins: &[String]) -> CorsLayer {
    let base = CorsLayer::new()
        .allow_methods(Any)
        .allow_headers(Any)
        .expose_headers([
            HeaderName::from_static("x-has-more"),
            HeaderName::from_static("x-oldest-seq"),
            HeaderName::from_static("x-trace-id"),
            HeaderName::from_static(PATCH_REVISION_HEADER),
        ]);
    if origins.iter().any(|o| o.trim() == "*") {
        return base.allow_origin(Any);
    }
    let parsed: Vec<HeaderValue> = if origins.is_empty() {
        [
            "http://localhost:3000",
            "http://127.0.0.1:3000",
            "http://localhost:8000",
            "http://127.0.0.1:8000",
        ]
        .iter()
        .filter_map(|o| HeaderValue::from_str(o).ok())
        .collect()
    } else {
        origins
            .iter()
            .filter_map(|o| HeaderValue::from_str(o.trim()).ok())
            .collect()
    };
    base.allow_origin(parsed)
}

async fn trace_layer(
    State(state): State<ApiState>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    state.metrics.record_http_request();
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let incoming_tp = request
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (traceparent, trace_id) = match incoming_tp {
        Some(tp) => {
            let tid = tp
                .split('-')
                .nth(1)
                .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            (tp, tid)
        }
        None => {
            let tid = Uuid::new_v4().simple().to_string();
            let sid = &Uuid::new_v4().simple().to_string()[..16];
            (format!("00-{tid}-{sid}-01"), tid)
        }
    };

    if let Ok(val) = HeaderValue::from_str(&trace_id) {
        request
            .headers_mut()
            .insert(HeaderName::from_static("x-trace-id"), val);
    }

    let mut response = crate::recovery::annotate(next.run(request).await, &trace_id).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    tracing::debug!(
        target: "agistack.http.trace",
        trace_id = %trace_id,
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        latency_ms = latency_ms,
        "http request settled"
    );

    if let Ok(val) = HeaderValue::from_str(&trace_id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-trace-id"), val);
    }
    if let Ok(val) = HeaderValue::from_str(&traceparent) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("traceparent"), val);
    }
    response
}

async fn auth_guard(
    State(state): State<ApiState>,
    headers: HeaderMap,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let path = request.uri().path().to_string();

    let Some(principal) = state.resolve_principal(auth_hdr, ipc_hdr, api_key_hdr, &path) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    };
    if let Some(resp) = crate::governance::enforce_tenant_active(&state, &principal).await {
        return resp;
    }
    request.extensions_mut().insert(principal);
    next.run(request).await
}

async fn health(State(state): State<ApiState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        profile: state.profile.clone(),
        version: state.plugin_manager.host_version().to_owned(),
        active_capabilities: state.kernel.context().active_capabilities(),
        active_plugins: state
            .kernel
            .active_manifests()
            .into_iter()
            .map(|m| m.id)
            .collect(),
    })
}

async fn get_profile(State(state): State<ApiState>) -> Json<HealthResponse> {
    health(State(state)).await
}

#[cfg(test)]
mod health_version_tests {
    use super::*;
    use agistack_plugins::PluginManager;
    use agistack_runtime::HostKernel;
    use agistack_vault_auth::TenantUserStore;
    use axum::http::Request;
    use tower::ServiceExt;

    use crate::tests::NoopWasmJsExecutor;

    async fn fetch_health_json(app: &Router, uri: &str) -> HealthResponse {
        let req = Request::builder()
            .uri(uri)
            .header("x-host-version", "9.9.9-spoofed")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn health_and_profile_reflect_immutable_host_version_and_match_snapshot() {
        let cases = [
            (None, "0.2.0"),
            (Some(""), "0.2.0"),
            (Some("   "), "0.2.0"),
            (Some("0.3.0-beta.1"), "0.3.0-beta.1"),
            (Some("0.3.0"), "0.3.0"),
        ];
        for (raw_version, expected) in cases {
            let dir = std::env::temp_dir().join(format!("agistack-health-ver-{}", Uuid::new_v4()));
            let kernel = HostKernel::new("desktop");
            let pm = PluginManager::new_with_host_version(
                "desktop",
                &dir,
                kernel.clone(),
                Arc::new(NoopWasmJsExecutor),
                raw_version,
            )
            .unwrap();
            let snapshot = pm.host_capabilities_snapshot();
            assert_eq!(snapshot.host_version, expected);
            assert_eq!(snapshot.host_api, "0.2.0");

            let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
            let state = ApiState::new("desktop", kernel, pm, identity).with_require_auth(false);
            let app = build_router(state, None);

            let health = fetch_health_json(&app, "/health?version=9.9.9").await;
            let profile = fetch_health_json(&app, "/api/v1/profile?version=9.9.9").await;
            assert_eq!(health.version, expected);
            assert_eq!(profile.version, expected);
            assert_eq!(health.version, snapshot.host_version);

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
