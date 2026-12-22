//! Host readiness probe (`GET /ready`) and isolated Prometheus metrics endpoint
//! (`GET /metrics` served strictly on `--metrics-bind`, never on the public router).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_plugins::BootstrapStatus;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use crate::state::ApiState;

const READINESS_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Process-local telemetry counters and RAII connection gauges.
#[derive(Debug)]
pub struct HostMetrics {
    started_at: Instant,
    active_ws_connections: AtomicU64,
    active_sse_connections: AtomicU64,
    http_requests_total: AtomicU64,
}

impl Default for HostMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl HostMetrics {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            active_ws_connections: AtomicU64::new(0),
            active_sse_connections: AtomicU64::new(0),
            http_requests_total: AtomicU64::new(0),
        }
    }

    pub fn track_ws_connection(self: &Arc<Self>) -> WsConnectionGuard {
        self.active_ws_connections.fetch_add(1, Ordering::Relaxed);
        WsConnectionGuard {
            metrics: Arc::clone(self),
        }
    }

    pub fn track_sse_connection(self: &Arc<Self>) -> SseConnectionGuard {
        self.active_sse_connections.fetch_add(1, Ordering::Relaxed);
        SseConnectionGuard {
            metrics: Arc::clone(self),
        }
    }

    pub fn record_http_request(&self) {
        self.http_requests_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn active_ws_connections(&self) -> u64 {
        self.active_ws_connections.load(Ordering::Relaxed)
    }

    pub fn active_sse_connections(&self) -> u64 {
        self.active_sse_connections.load(Ordering::Relaxed)
    }

    pub fn http_requests_total(&self) -> u64 {
        self.http_requests_total.load(Ordering::Relaxed)
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.elapsed().as_secs()
    }
}

/// RAII guard tracking an active WebSocket connection in [`HostMetrics`].
pub struct WsConnectionGuard {
    metrics: Arc<HostMetrics>,
}

impl Drop for WsConnectionGuard {
    fn drop(&mut self) {
        self.metrics
            .active_ws_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// RAII guard tracking an active SSE stream in [`HostMetrics`].
pub struct SseConnectionGuard {
    metrics: Arc<HostMetrics>,
}

impl Drop for SseConnectionGuard {
    fn drop(&mut self) {
        self.metrics
            .active_sse_connections
            .fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) struct ReadinessReport {
    pub ready: bool,
    pub draining: bool,
    pub database: &'static str,
    pub plugins: &'static str,
}

pub(crate) async fn evaluate_readiness(state: &ApiState) -> ReadinessReport {
    let draining = state.is_draining();
    let (plugins, plugins_ok) = if !state.require_plugin_bootstrap_ready {
        ("ready", true)
    } else {
        match state.plugin_manager.bootstrap_state().status {
            BootstrapStatus::Completed => ("ready", true),
            BootstrapStatus::Idle | BootstrapStatus::Running => ("bootstrapping", false),
            BootstrapStatus::Failed => ("degraded", false),
        }
    };

    if draining {
        let database = if state.readiness_check.is_some() {
            "draining"
        } else {
            "local"
        };
        return ReadinessReport {
            ready: false,
            draining: true,
            database,
            plugins,
        };
    }

    let (database, db_ok) = match &state.readiness_check {
        None => ("local", true),
        Some(check) => match tokio::time::timeout(READINESS_CHECK_TIMEOUT, check.check()).await {
            Ok(Ok(())) => ("ok", true),
            Ok(Err(_)) | Err(_) => ("unavailable", false),
        },
    };

    ReadinessReport {
        ready: db_ok && plugins_ok,
        draining: false,
        database,
        plugins,
    }
}

/// Kubernetes-compatible readiness probe mounted at `GET /ready`.
///
/// Emits strictly non-sensitive status tokens (`ready`, `draining`, `database`, `plugins`)
/// with zero internal URLs or credentials.
pub async fn ready_handler(State(state): State<ApiState>) -> Response {
    let report = evaluate_readiness(&state).await;
    let status = if report.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(json!({
            "ready": report.ready,
            "draining": report.draining,
            "database": report.database,
            "plugins": report.plugins,
        })),
    )
        .into_response()
}

/// Build an isolated Axum router serving strictly `GET /metrics` in Prometheus text 0.0.4 format.
pub fn build_metrics_router(state: ApiState) -> Router {
    Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(state)
}

async fn metrics_handler(State(state): State<ApiState>) -> Response {
    let readiness = evaluate_readiness(&state).await;
    let ready_val = u8::from(readiness.ready);
    let active_ws = state.metrics.active_ws_connections();
    let active_sse = state.metrics.active_sse_connections();
    let http_total = state.metrics.http_requests_total();
    let active_plugins = state.kernel.active_manifests().len();
    let uptime_secs = state.metrics.uptime_seconds();

    let mut body = String::with_capacity(768);
    let _ = writeln!(
        body,
        "# HELP agistack_up Whether the agistack-host process is alive."
    );
    let _ = writeln!(body, "# TYPE agistack_up gauge");
    let _ = writeln!(body, "agistack_up 1");

    let _ = writeln!(
        body,
        "# HELP agistack_ready Whether the agistack-host instance is ready to serve traffic."
    );
    let _ = writeln!(body, "# TYPE agistack_ready gauge");
    let _ = writeln!(body, "agistack_ready {ready_val}");

    let _ = writeln!(
        body,
        "# HELP agistack_active_ws_connections Number of active WebSocket connections."
    );
    let _ = writeln!(body, "# TYPE agistack_active_ws_connections gauge");
    let _ = writeln!(body, "agistack_active_ws_connections {active_ws}");

    let _ = writeln!(
        body,
        "# HELP agistack_active_sse_connections Number of active SSE streams."
    );
    let _ = writeln!(body, "# TYPE agistack_active_sse_connections gauge");
    let _ = writeln!(body, "agistack_active_sse_connections {active_sse}");

    let _ = writeln!(
        body,
        "# HELP agistack_http_requests_total Total HTTP requests handled by the main router."
    );
    let _ = writeln!(body, "# TYPE agistack_http_requests_total counter");
    let _ = writeln!(body, "agistack_http_requests_total {http_total}");

    let _ = writeln!(
        body,
        "# HELP agistack_active_plugins Number of currently active plugins."
    );
    let _ = writeln!(body, "# TYPE agistack_active_plugins gauge");
    let _ = writeln!(body, "agistack_active_plugins {active_plugins}");

    let _ = writeln!(
        body,
        "# HELP agistack_uptime_seconds Process uptime in seconds."
    );
    let _ = writeln!(body, "# TYPE agistack_uptime_seconds gauge");
    let _ = writeln!(body, "agistack_uptime_seconds {uptime_secs}");

    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(PROMETHEUS_CONTENT_TYPE),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use agistack_plugins::PluginManager;
    use agistack_runtime::HostKernel;
    use agistack_vault_auth::TenantUserStore;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::routes::build_router;
    use crate::state::ReadinessCheck;
    use crate::tests::NoopWasmJsExecutor;

    struct ToggleReadinessCheck {
        healthy: Arc<AtomicBool>,
    }

    #[async_trait]
    impl ReadinessCheck for ToggleReadinessCheck {
        async fn check(&self) -> Result<(), String> {
            if self.healthy.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("postgres://user:super-secret-password@db.internal:5432/agistack failed".into())
            }
        }
    }

    fn make_state(profile: &str, bootstrap_json: Option<Value>) -> (ApiState, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("agistack-api-metrics-{}", uuid::Uuid::new_v4()));
        if let Some(marker) = bootstrap_json {
            let profile_dir = dir.join("profiles").join(profile);
            std::fs::create_dir_all(&profile_dir).unwrap();
            std::fs::write(
                profile_dir.join(".bootstrap-state.json"),
                serde_json::to_vec(&marker).unwrap(),
            )
            .unwrap();
        }
        let kernel = HostKernel::new(profile);
        let pm = PluginManager::new(profile, &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        let state = ApiState::new(profile, kernel, pm, identity);
        (state, dir)
    }

    async fn json_body(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn ready_returns_503_when_draining_or_db_unhealthy_or_plugins_bootstrapping() {
        // 1. Local mode without readiness check -> 200 with database="local".
        let (local_state, local_dir) = make_state("desktop", None);
        let local_app = build_router(local_state.clone(), None);
        let ok = local_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let body = json_body(ok).await;
        assert_eq!(body["ready"], true);
        assert_eq!(body["draining"], false);
        assert_eq!(body["database"], "local");
        assert_eq!(body["plugins"], "ready");

        // Marking draining immediately flips /ready to 503 with draining=true.
        local_state.mark_draining();
        let draining = local_app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(draining.status(), StatusCode::SERVICE_UNAVAILABLE);
        let drain_body = json_body(draining).await;
        assert_eq!(drain_body["ready"], false);
        assert_eq!(drain_body["draining"], true);
        let _ = std::fs::remove_dir_all(&local_dir);

        // 2. Cloud mode with ReadinessCheck + completed bootstrap -> 200, then 503 when DB fails.
        let healthy = Arc::new(AtomicBool::new(true));
        let (cloud_state, cloud_dir) = make_state(
            "cloud",
            Some(json!({ "completed": true, "status": "completed" })),
        );
        let cloud_state = cloud_state
            .with_require_plugin_bootstrap_ready(true)
            .with_readiness_check(Arc::new(ToggleReadinessCheck {
                healthy: Arc::clone(&healthy),
            }));
        let cloud_app = build_router(cloud_state.clone(), None);

        let ok = cloud_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let body = json_body(ok).await;
        assert_eq!(body["ready"], true);
        assert_eq!(body["database"], "ok");
        assert_eq!(body["plugins"], "ready");

        healthy.store(false, Ordering::Release);
        let db_down = cloud_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(db_down.status(), StatusCode::SERVICE_UNAVAILABLE);
        let raw_bytes = axum::body::to_bytes(db_down.into_body(), 64 * 1024)
            .await
            .unwrap();
        let raw_text = String::from_utf8(raw_bytes.to_vec()).unwrap();
        assert!(!raw_text.contains("super-secret-password"));
        assert!(!raw_text.contains("postgres://"));
        let db_body: Value = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(db_body["ready"], false);
        assert_eq!(db_body["database"], "unavailable");
        let _ = std::fs::remove_dir_all(&cloud_dir);

        // 3. While plugin bootstrap status is Running -> 503 with plugins="bootstrapping".
        let (boot_state, boot_dir) = make_state(
            "cloud",
            Some(json!({ "completed": false, "status": "running" })),
        );
        let boot_state = boot_state.with_require_plugin_bootstrap_ready(true);
        let boot_app = build_router(boot_state, None);
        let booting = boot_app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(booting.status(), StatusCode::SERVICE_UNAVAILABLE);
        let boot_body = json_body(booting).await;
        assert_eq!(boot_body["ready"], false);
        assert_eq!(boot_body["plugins"], "bootstrapping");
        let _ = std::fs::remove_dir_all(&boot_dir);

        // 4. Failed plugin bootstrap -> 503 with plugins="degraded".
        let (fail_state, fail_dir) = make_state(
            "cloud",
            Some(json!({ "completed": false, "status": "failed" })),
        );
        let fail_state = fail_state.with_require_plugin_bootstrap_ready(true);
        let fail_app = build_router(fail_state, None);
        let degraded = fail_app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(degraded.status(), StatusCode::SERVICE_UNAVAILABLE);
        let degraded_body = json_body(degraded).await;
        assert_eq!(degraded_body["ready"], false);
        assert_eq!(degraded_body["plugins"], "degraded");
        let _ = std::fs::remove_dir_all(&fail_dir);
    }

    #[tokio::test]
    async fn metrics_router_exposes_prometheus_gauges_and_ws_sse_counts() {
        let (state, dir) = make_state("cloud", None);
        let state = state
            .with_ipc_secret("top-secret-ipc-value-do-not-leak")
            .with_jwt_secret(b"top-secret-jwt-signing-key-value-32b".to_vec());
        let main_app = build_router(state.clone(), None);
        let metrics_app = build_metrics_router(state.clone());

        // Main router MUST NOT expose /metrics.
        let main_metrics = main_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(main_metrics.status(), StatusCode::NOT_FOUND);

        // Exercise main router so http_requests_total increments.
        let _ = main_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        let ws_guard = state.metrics.track_ws_connection();
        let sse_guard = state.metrics.track_sse_connection();

        let resp = metrics_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.starts_with("text/plain; version=0.0.4"));

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(text.contains("agistack_up 1\n"));
        assert!(text.contains("agistack_ready 1\n"));
        assert!(text.contains("agistack_active_ws_connections 1\n"));
        assert!(text.contains("agistack_active_sse_connections 1\n"));
        assert!(text.contains("agistack_http_requests_total 2\n"));
        assert!(text.contains("agistack_active_plugins "));
        assert!(text.contains("agistack_uptime_seconds "));
        assert!(!text.contains("top-secret-ipc-value-do-not-leak"));
        assert!(!text.contains("top-secret-jwt-signing-key-value-32b"));

        drop(ws_guard);
        drop(sse_guard);
        state.mark_draining();

        let after = metrics_app
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let after_text = String::from_utf8(
            axum::body::to_bytes(after.into_body(), 64 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(after_text.contains("agistack_ready 0\n"));
        assert!(after_text.contains("agistack_active_ws_connections 0\n"));
        assert!(after_text.contains("agistack_active_sse_connections 0\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
