//! `agistack-api`: thin Zero-Privilege Host Axum HTTP + multiplexed 3-frame
//! WebSocket transport shell with automatic `ts-rs` TypeScript contract export.

mod client_assets;
mod client_leases;
pub mod client_tickets;
pub mod contracts_device_auth;
pub mod contracts_dynamic;
pub mod contracts_host;
pub mod contracts_plugins;
pub mod contracts_profile;
pub mod dynamic_router;
pub mod governance;
pub mod metrics;
pub mod network_policy;
pub mod notification_preferences;
mod plugin_events;
mod recovery;
pub mod routes;
pub mod routes_events_sse;
pub mod routes_host_admin;
pub mod routes_host_auth;
pub mod routes_plugins;
pub mod routes_session_plugins;
pub mod state;
pub mod ws;
pub mod ws_ticket;

pub use governance::{GovernanceDenial, TenantGovernanceGuard};
pub use network_policy::HostNetworkPolicyManager;
pub use routes::build_router;
pub use state::{ApiState, HostWsRegistry, PluginWsHandler, ReadinessCheck, WsAuthOutcome};
pub use ws_ticket::WsTicketStore;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agistack_plugins::PluginManager;
    use agistack_runtime::PluginFactory;
    use agistack_runtime::{
        route_handler, DeclaredPermission, HostKernel, JsExecOutcome, JsExecRequest, JsToolInvoker,
        PluginBodyStream, PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind,
        RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi, WasmJsExecutorPort,
        ZeroPrivilegePlugin,
    };
    use agistack_vault_auth::{TenantRole, TenantUserStore};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;

    pub(crate) struct NoopWasmJsExecutor;

    #[async_trait]
    impl WasmJsExecutorPort for NoopWasmJsExecutor {
        async fn execute(
            &self,
            _request: &JsExecRequest,
            _invoker: &dyn JsToolInvoker,
        ) -> RuntimeResult<JsExecOutcome> {
            Err(RuntimeError::Other(
                "noop executor in api unit tests".into(),
            ))
        }

        fn validate_js_syntax(&self, _source: &str) -> RuntimeResult<()> {
            Ok(())
        }
    }

    mod notification_preferences;
    mod plugin_stream;

    struct SamplePlugin;

    impl SamplePlugin {
        fn build_manifest() -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "demo.hello",
                "Demo Hello",
                "1.0.0",
                PluginRuntimeKind::NativeModule,
            );
            m.permissions.required = vec![
                "route:register:/greet".into(),
                "route:register:/stream".into(),
            ];
            m.permissions.required.push("event:publish:demo.*".into());
            m.events.publishes = serde_json::from_value(json!([
                {"topic":"demo.public", "client_visible":true},
                {"topic":"demo.private"}
            ]))
            .unwrap();
            m.permissions.declares.push(DeclaredPermission {
                id: "demo.hello:read".into(),
                description: "Read demo greeting".into(),
                default_roles: vec!["owner".into(), "admin".into(), "member".into()],
            });
            m.routes.push(PluginRouteSpec {
                response_mode: Default::default(),
                method: "GET".into(),
                path: "/greet".into(),
                auth: RouteAuthMode::Required,
                permission: Some("demo.hello:read".into()),
                description: "Returns greeting with tenant".into(),
                request_schema: None,
                response_schema: None,
            });
            m.routes.push(PluginRouteSpec {
                response_mode: agistack_runtime::RouteResponseMode::SseStream,
                method: "GET".into(),
                path: "/stream".into(),
                auth: RouteAuthMode::Required,
                permission: Some("demo.hello:read".into()),
                description: "Returns streaming SSE response".into(),
                request_schema: None,
                response_schema: None,
            });
            m
        }
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for SamplePlugin {
        fn manifest(&self) -> PluginManifestV2 {
            Self::build_manifest()
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            host.routes_register(
                "GET",
                "/greet",
                route_handler(|req| async move {
                    PluginHttpResponse::ok_json(&json!({
                        "hello": req.principal.user_id,
                        "tenant": req.principal.tenant_id,
                    }))
                }),
            )?;
            host.routes_register(
                "GET",
                "/stream",
                route_handler(|req| async move {
                    if req.query_param("invalid").is_some() {
                        return PluginHttpResponse::ok_json(&json!({}));
                    }
                    let s: PluginBodyStream = Box::pin(futures::stream::iter(vec![
                        Ok(agistack_runtime::format_sse_frame(
                            None,
                            Some("1"),
                            r#"{"chunk":1}"#,
                        )),
                        Ok(agistack_runtime::format_sse_frame(
                            None,
                            Some("2"),
                            r#"{"chunk":2}"#,
                        )),
                    ]));
                    PluginHttpResponse::sse(s).with_header("content-length", "99999")
                }),
            )?;
            Ok(())
        }
    }

    struct SampleFactory;
    impl PluginFactory for SampleFactory {
        fn manifest(&self) -> PluginManifestV2 {
            SamplePlugin::build_manifest()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            Arc::new(SamplePlugin)
        }
    }

    #[tokio::test]
    async fn host_enforces_ipc_secret_dynamic_routes_streaming_and_rbac_permissions() {
        let dir = std::env::temp_dir().join(format!("agistack-api-host-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("desktop");
        let pm = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(NoopWasmJsExecutor),
        );
        pm.register_native_plugin(Arc::new(SampleFactory));
        pm.bootstrap_all(&["demo.hello".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        let state =
            ApiState::new("desktop", kernel, pm, identity).with_ipc_secret("one-shot-secret-xyz");
        let app = build_router(state, None);

        // Unauthorized request MUST return 401.
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized request dispatches strictly to /api/v1/p/demo.hello/greet.
        let ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(ok.into_body(), 64 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["tenant"], "default");

        // Streaming SSE plugin route streams chunks and strips hop-by-hop content-length.
        let streamed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/stream")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(streamed.status(), StatusCode::OK);
        assert!(streamed.headers().get(header::CONTENT_LENGTH).is_none());
        let ct = streamed
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(ct.starts_with("text/event-stream"));
        let stream_bytes = axum::body::to_bytes(streamed.into_body(), 64 * 1024)
            .await
            .unwrap();
        let stream_text = String::from_utf8(stream_bytes.to_vec()).unwrap();
        assert!(stream_text.contains(r#"data: {"chunk":1}"#));
        assert!(stream_text.contains(r#"data: {"chunk":2}"#));

        // Disabling plugin immediately unregisters its route -> 503 plugin_disabled!
        let toggle = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/plugins/demo.hello/toggle")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(toggle.status(), StatusCode::OK);

        let after = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", "Bearer one-shot-secret-xyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::SERVICE_UNAVAILABLE);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cloud_mode_enforces_tenant_rbac_on_plugin_declared_permissions() {
        let dir = std::env::temp_dir().join(format!("agistack-api-rbac-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        pm.register_native_plugin(Arc::new(SampleFactory));
        pm.bootstrap_all(&["demo.hello".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("acme", "Acme").unwrap();
        let (_, _) = identity
            .create_user(
                "viewer@acme.io",
                "Viewer",
                "pass1234",
                "acme",
                TenantRole::Viewer,
            )
            .unwrap();
        let (_, _) = identity
            .create_user(
                "member@acme.io",
                "Member",
                "pass1234",
                "acme",
                TenantRole::Member,
            )
            .unwrap();

        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(b"test-secret".to_vec());
        let app = build_router(state, None);

        // Login as Viewer -> lacks `demo.hello:read` -> 403 Forbidden!
        let login_viewer = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"email":"viewer@acme.io","password":"pass1234","tenant_id":"acme"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_viewer.status(), StatusCode::OK);
        let viewer_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(login_viewer.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let viewer_tok = viewer_json["token"].as_str().unwrap();

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", format!("Bearer {viewer_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        // Login as Member -> has `demo.hello:read` -> 200 OK with tenant="acme"!
        let login_member = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"email":"member@acme.io","password":"pass1234","tenant_id":"acme"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let member_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(login_member.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let member_tok = member_json["token"].as_str().unwrap();

        let allowed = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/p/demo.hello/greet")
                    .header("authorization", format!("Bearer {member_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        let allowed_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(allowed.into_body(), 64 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(allowed_json["tenant"], "acme");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
