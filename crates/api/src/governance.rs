//! Authoritative tenant suspension and platform superadmin gates in the Data Plane Host
//! (`crates/api` + `apps/host`) backed by shared PostgreSQL governance state.
//!
//! Turn concurrency quota admission (`concurrent_turns`) is enforced at the unified business
//! execution boundary inside `agistack_harness::runtime::TurnQuotaPort` rather than HTTP
//! transport lifetimes so HTTP unary/detached requests, WebSocket commands, resumes, and
//! subagent executions share one renewable, cancellation-fenced lease lifecycle.

use async_trait::async_trait;

/// Structured data-plane governance rejection returned before dispatching plugin handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GovernanceDenial {
    /// Tenant is `suspended`, `deprovisioning`, or does not exist in the authoritative identity table.
    TenantSuspended(String),
    /// Tenant exceeded an authoritative quota limit (e.g. `concurrent_turns`).
    QuotaExceeded(String),
    /// Fail-closed backend storage error during governance check.
    Unavailable(String),
}

/// Pluggable data-plane governance guard wired by `apps/host` in Cloud PostgreSQL mode.
#[async_trait]
pub trait TenantGovernanceGuard: Send + Sync {
    /// Ensure `tenant_id` exists and is currently `active` (not `suspended` or `deprovisioning`).
    async fn ensure_tenant_active(&self, tenant_id: &str) -> Result<(), GovernanceDenial>;
}

/// Returns true when a Cloud multi-tenant route mutates process-global sandbox infrastructure
/// that must strictly require a platform superadmin principal.
pub(crate) fn requires_cloud_platform_superadmin(
    require_auth: bool,
    plugin_id: &str,
    method: &str,
    relative_path: &str,
) -> bool {
    require_auth
        && plugin_id == "agistack.cloud-sandbox"
        && method == "POST"
        && relative_path.trim_matches('/') == "configure"
}

/// Enforce active tenant status for any authenticated non-superadmin request when a
/// [`TenantGovernanceGuard`] is wired into [`crate::state::ApiState`].
pub(crate) async fn enforce_tenant_active(
    state: &crate::state::ApiState,
    principal: &agistack_runtime::PrincipalContext,
) -> Option<axum::response::Response> {
    if !state.require_auth || principal.auth_method == "none" || principal.is_platform_superadmin()
    {
        return None;
    }
    let guard = state.governance_guard.as_ref()?;
    match guard.ensure_tenant_active(&principal.tenant_id).await {
        Ok(()) => None,
        Err(denial) => Some(denial_to_response(denial)),
    }
}

/// Convert a [`GovernanceDenial`] into a structured Axum HTTP response.
pub(crate) fn denial_to_response(denial: GovernanceDenial) -> axum::response::Response {
    use axum::response::IntoResponse;
    let (code, err_name, msg) = denial_parts(denial);
    (
        code,
        axum::Json(serde_json::json!({ "error": err_name, "message": msg })),
    )
        .into_response()
}

/// Decompose a [`GovernanceDenial`] into `(StatusCode, error_code, message)`.
pub(crate) fn denial_parts(
    denial: GovernanceDenial,
) -> (axum::http::StatusCode, &'static str, String) {
    use axum::http::StatusCode;
    match denial {
        GovernanceDenial::TenantSuspended(m) => (StatusCode::FORBIDDEN, "tenant_suspended", m),
        GovernanceDenial::QuotaExceeded(m) => (StatusCode::TOO_MANY_REQUESTS, "quota_exceeded", m),
        GovernanceDenial::Unavailable(m) => {
            (StatusCode::SERVICE_UNAVAILABLE, "governance_unavailable", m)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, RwLock};

    use agistack_contracts::{ClientWireCommand, ServerWireFrame};
    use agistack_plugins::PluginManager;
    use agistack_runtime::{
        route_handler, DeclaredPermission, EffectStack, HostKernel, PluginFactory,
        PluginHttpResponse, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, RouteAuthMode,
        RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
    };
    use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole, TenantUserStore};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use futures::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message as WsMsg;
    use tower::ServiceExt;

    use crate::governance::{
        requires_cloud_platform_superadmin, GovernanceDenial, TenantGovernanceGuard,
    };
    use crate::tests::NoopWasmJsExecutor;
    use crate::{build_router, ApiState};

    struct FakeGuard {
        suspended: RwLock<BTreeSet<String>>,
    }

    #[async_trait]
    impl TenantGovernanceGuard for FakeGuard {
        async fn ensure_tenant_active(&self, tenant_id: &str) -> Result<(), GovernanceDenial> {
            if self.suspended.read().expect("lock").contains(tenant_id) {
                return Err(GovernanceDenial::TenantSuspended(format!(
                    "tenant '{tenant_id}' is suspended"
                )));
            }
            Ok(())
        }
    }

    struct StubPlugin {
        manifest: PluginManifestV2,
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for StubPlugin {
        fn manifest(&self) -> PluginManifestV2 {
            self.manifest.clone()
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            for r in &self.manifest.routes {
                host.routes_register(
                    &r.method,
                    &r.path,
                    route_handler(|_| async {
                        PluginHttpResponse::ok_json(&json!({ "ok": true }))
                    }),
                )?;
            }
            Ok(())
        }
    }

    struct StubFactory {
        manifest: PluginManifestV2,
    }

    impl PluginFactory for StubFactory {
        fn manifest(&self) -> PluginManifestV2 {
            self.manifest.clone()
        }

        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            Arc::new(StubPlugin {
                manifest: self.manifest.clone(),
            })
        }
    }

    fn make_manifest(id: &str, method: &str, path: &str, perm: &str) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(id, id, "1.0.0", PluginRuntimeKind::NativeModule);
        m.permissions.required = vec![format!("route:register:{path}")];
        m.permissions.declares = vec![DeclaredPermission {
            id: perm.into(),
            description: "test perm".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        }];
        m.routes = vec![PluginRouteSpec {
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(perm.into()),
            response_mode: agistack_runtime::RouteResponseMode::Unary,
            description: "stub".into(),
            request_schema: None,
            response_schema: None,
        }];
        m
    }

    fn mint_jwt(secret: &[u8], tenant_id: &str, user_id: &str, role: TenantRole) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_secs();
        sign_session_token(
            &AuthClaims {
                user_id: user_id.into(),
                tenant_id: tenant_id.into(),
                email: format!("{user_id}@example.test"),
                role,
                issued_at_secs: now,
                expires_at_secs: now + 3600,
                session_id: format!("sess-{user_id}"),
            },
            secret,
        )
        .expect("sign token")
    }

    #[test]
    fn route_matchers_cover_cloud_sandbox_configure_and_trailing_slashes() {
        assert!(requires_cloud_platform_superadmin(
            true,
            "agistack.cloud-sandbox",
            "POST",
            "/configure"
        ));
        assert!(requires_cloud_platform_superadmin(
            true,
            "agistack.cloud-sandbox",
            "POST",
            "/configure/"
        ));
        assert!(!requires_cloud_platform_superadmin(
            false,
            "agistack.cloud-sandbox",
            "POST",
            "/configure"
        ));
        assert!(!requires_cloud_platform_superadmin(
            true,
            "agistack.cloud-sandbox",
            "GET",
            "/configure"
        ));
    }

    #[tokio::test]
    async fn cloud_sandbox_configure_requires_platform_superadmin_in_cloud_mode() {
        let dir = std::env::temp_dir().join(format!("agistack-gov-sbx-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        pm.register_native_plugin(Arc::new(StubFactory {
            manifest: make_manifest(
                "agistack.cloud-sandbox",
                "POST",
                "/configure",
                "agistack.cloud-sandbox:configure",
            ),
        }));
        pm.bootstrap_all(&["agistack.cloud-sandbox".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("tenant-alpha", "Alpha").unwrap();
        let (admin_u, _) = identity
            .create_user(
                "admin@alpha.test",
                "Alpha Admin",
                "Pass1234!",
                "tenant-alpha",
                TenantRole::Admin,
            )
            .unwrap();
        let (super_u, _) = identity
            .create_user(
                "super@example.test",
                "Super",
                "Pass1234!",
                "tenant-alpha",
                TenantRole::Superadmin,
            )
            .unwrap();

        let secret = b"test-host-jwt-secret-key-at-least-32-chars".to_vec();
        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(secret.clone());
        let app = build_router(state, None);

        let admin_tok = mint_jwt(&secret, "tenant-alpha", &admin_u.id, TenantRole::Admin);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/p/agistack.cloud-sandbox/configure")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let super_tok = mint_jwt(&secret, "tenant-alpha", &super_u.id, TenantRole::Superadmin);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/p/agistack.cloud-sandbox/configure")
                    .header(header::AUTHORIZATION, format!("Bearer {super_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn governance_guard_blocks_suspended_tenants_on_dynamic_plugin_routes() {
        let dir = std::env::temp_dir().join(format!("agistack-gov-turn-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        pm.register_native_plugin(Arc::new(StubFactory {
            manifest: make_manifest(
                "agistack.agent-runtime",
                "POST",
                "/sessions/{id}/messages",
                "agistack.agent-runtime:run",
            ),
        }));
        pm.bootstrap_all(&["agistack.agent-runtime".into()]).await;

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("tenant-alpha", "Alpha").unwrap();
        identity.ensure_tenant("tenant-beta", "Beta").unwrap();
        let (alpha_u, _) = identity
            .create_user(
                "u@alpha.test",
                "Alpha User",
                "Pass1234!",
                "tenant-alpha",
                TenantRole::Member,
            )
            .unwrap();
        let (beta_u, _) = identity
            .create_user(
                "u@beta.test",
                "Beta User",
                "Pass1234!",
                "tenant-beta",
                TenantRole::Member,
            )
            .unwrap();

        let guard = Arc::new(FakeGuard {
            suspended: RwLock::new(BTreeSet::from(["tenant-beta".to_string()])),
        });
        let secret = b"test-host-jwt-secret-key-at-least-32-chars".to_vec();
        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(secret.clone())
            .with_governance_guard(guard);
        let app = build_router(state, None);

        // Suspended tenant-beta -> 403 Forbidden
        let beta_tok = mint_jwt(&secret, "tenant-beta", &beta_u.id, TenantRole::Member);
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/p/agistack.agent-runtime/sessions/s1/messages")
                    .header(header::AUTHORIZATION, format!("Bearer {beta_tok}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Active tenant-alpha -> 200 OK
        let alpha_tok = mint_jwt(&secret, "tenant-alpha", &alpha_u.id, TenantRole::Member);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/p/agistack.agent-runtime/sessions/s1/messages")
                    .header(header::AUTHORIZATION, format!("Bearer {alpha_tok}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn suspended_tenant_blocked_across_host_login_ws_ticket_and_sse_routes() {
        let dir = std::env::temp_dir().join(format!("agistack-gov-host-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("tenant-alpha", "Alpha").unwrap();
        identity.ensure_tenant("tenant-beta", "Beta").unwrap();
        let (alpha_u, _) = identity
            .create_user(
                "ok@alpha.test",
                "Alpha User",
                "Pass1234!",
                "tenant-alpha",
                TenantRole::Member,
            )
            .unwrap();
        let (beta_u, _) = identity
            .create_user(
                "blocked@beta.test",
                "Beta User",
                "Pass1234!",
                "tenant-beta",
                TenantRole::Member,
            )
            .unwrap();

        let guard = Arc::new(FakeGuard {
            suspended: RwLock::new(BTreeSet::from(["tenant-beta".to_string()])),
        });
        let secret = b"test-host-jwt-secret-key-at-least-32-chars".to_vec();
        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(secret.clone())
            .with_governance_guard(guard);
        let app = build_router(state, None);

        // 1. Suspended tenant login -> 403 Forbidden (active tenant login -> 200 OK).
        let login_beta = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "email": "blocked@beta.test",
                            "password": "Pass1234!",
                            "tenant_id": "tenant-beta"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_beta.status(), StatusCode::FORBIDDEN);

        let login_alpha = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "email": "ok@alpha.test",
                            "password": "Pass1234!",
                            "tenant_id": "tenant-alpha"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_alpha.status(), StatusCode::OK);

        // 2. Existing JWT for suspended tenant blocked across auth_guard (/auth/me, /ws/ticket)
        //    and SSE endpoints (/events/stream, /p/{id}/events/stream).
        let beta_tok = mint_jwt(&secret, "tenant-beta", &beta_u.id, TenantRole::Member);
        let alpha_tok = mint_jwt(&secret, "tenant-alpha", &alpha_u.id, TenantRole::Member);

        for (method, uri) in [
            ("GET", "/api/v1/auth/me"),
            ("POST", "/api/v1/ws/ticket"),
            ("GET", "/api/v1/events/stream?topic=wire.*"),
            (
                "GET",
                "/api/v1/p/agistack.agent-runtime/events/stream?topic=test.*",
            ),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::AUTHORIZATION, format!("Bearer {beta_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 tenant_suspended on {method} {uri}"
            );
        }

        // Active tenant still gets 200 on /api/v1/auth/me and /api/v1/ws/ticket.
        for (method, uri) in [("GET", "/api/v1/auth/me"), ("POST", "/api/v1/ws/ticket")] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::AUTHORIZATION, format!("Bearer {alpha_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "expected 200 on {method} {uri}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn live_ws_blocks_commands_after_mid_session_tenant_suspension_and_maps_quota_error() {
        let dir = std::env::temp_dir().join(format!("agistack-gov-ws-{}", uuid::Uuid::new_v4()));
        let kernel = HostKernel::new("cloud");
        let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
        pm.register_native_plugin(Arc::new(StubFactory {
            manifest: make_manifest(
                "agistack.agent-runtime",
                "POST",
                "/sessions/{id}/messages",
                "agistack.agent-runtime:write",
            ),
        }));
        pm.bootstrap_all(&["agistack.agent-runtime".into()]).await;

        let fx = EffectStack::new();
        kernel
            .events()
            .handle(
                "agistack.agent-runtime",
                "agent.command.authorize",
                Arc::new(|env| {
                    Box::pin(async move {
                        Ok(json!({
                            "session_id": env.payload["session_id"],
                            "tenant_id": env.tenant_id
                        }))
                    })
                }),
                &fx,
            )
            .unwrap();
        kernel
            .events()
            .handle(
                "agistack.agent-runtime",
                "agent.command.send_message",
                Arc::new(|_| {
                    Box::pin(async move {
                        Err(RuntimeError::Other(
                            "QUOTA_EXCEEDED: tenant 'tenant-alpha' exceeded 'concurrent_turns' quota"
                                .into(),
                        ))
                    })
                }),
                &fx,
            )
            .unwrap();

        let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
        identity.ensure_tenant("tenant-alpha", "Alpha").unwrap();
        let (alpha_u, _) = identity
            .create_user(
                "ws@alpha.test",
                "Alpha WS",
                "Pass1234!",
                "tenant-alpha",
                TenantRole::Member,
            )
            .unwrap();

        let guard = Arc::new(FakeGuard {
            suspended: RwLock::new(BTreeSet::new()),
        });
        let secret = b"test-host-jwt-secret-key-at-least-32-chars".to_vec();
        let state = ApiState::new("cloud", kernel, pm, identity)
            .with_require_auth(true)
            .with_jwt_secret(secret.clone())
            .with_governance_guard(Arc::clone(&guard) as Arc<dyn TenantGovernanceGuard>);
        let app = build_router(state, None);

        // Mint WS ticket while tenant-alpha is active.
        let alpha_tok = mint_jwt(&secret, "tenant-alpha", &alpha_u.id, TenantRole::Member);
        let ticket_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/ws/ticket")
                    .header(header::AUTHORIZATION, format!("Bearer {alpha_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ticket_resp.status(), StatusCode::OK);
        let ticket_bytes = axum::body::to_bytes(ticket_resp.into_body(), 16 * 1024)
            .await
            .unwrap();
        let ticket_json: serde_json::Value = serde_json::from_slice(&ticket_bytes).unwrap();
        let ticket = ticket_json["ticket"].as_str().unwrap().to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}/api/v1/ws?ticket={ticket}");
        let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

        // 1. Active tenant hitting backend quota limit receives structured QUOTA_EXCEEDED error.
        let cmd_quota = ClientWireCommand::SendMessage {
            session_id: "sess-ws-1".into(),
            message: "hello".into(),
            preset_id: None,
            attachment_ids: vec![],
            operation_id: None,
        };
        ws.send(WsMsg::Text(serde_json::to_string(&cmd_quota).unwrap()))
            .await
            .unwrap();
        let frame1_text = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let frame1: ServerWireFrame = serde_json::from_str(&frame1_text).unwrap();
        match frame1 {
            ServerWireFrame::Error { failure, .. } => {
                assert_eq!(
                    failure.as_ref().map(|f| f.code.as_str()),
                    Some("QUOTA_EXCEEDED")
                );
            }
            other => panic!("expected QUOTA_EXCEEDED error frame, got {other:?}"),
        }

        // 2. Suspend tenant-alpha mid-connection -> subsequent WS SendMessage rejected with TENANT_SUSPENDED.
        guard
            .suspended
            .write()
            .expect("lock")
            .insert("tenant-alpha".to_string());
        let cmd_suspended = ClientWireCommand::SendMessage {
            session_id: "sess-ws-1".into(),
            message: "after suspend".into(),
            preset_id: None,
            attachment_ids: vec![],
            operation_id: Some("op-after-suspend".into()),
        };
        ws.send(WsMsg::Text(serde_json::to_string(&cmd_suspended).unwrap()))
            .await
            .unwrap();
        let frame2_text = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        let frame2: ServerWireFrame = serde_json::from_str(&frame2_text).unwrap();
        match frame2 {
            ServerWireFrame::Error { failure, .. } => {
                assert_eq!(
                    failure.as_ref().map(|f| f.code.as_str()),
                    Some("TENANT_SUSPENDED")
                );
            }
            other => panic!("expected TENANT_SUSPENDED error frame, got {other:?}"),
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
