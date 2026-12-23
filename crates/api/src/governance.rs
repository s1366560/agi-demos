//! Authoritative tenant suspension, turn concurrency admission, and platform superadmin gates
//! in the Data Plane Host (`crates/api` + `apps/host`) from shared PostgreSQL governance state.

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

    /// Atomically reserve 1 unit of `concurrent_turns` before executing a turn, returning the
    /// `reservation_id` to release on completion.
    async fn reserve_concurrent_turn(
        &self,
        tenant_id: &str,
        resource_ref: &str,
        idempotency_key: &str,
    ) -> Result<String, GovernanceDenial>;

    /// Release a previously acquired turn reservation when the request finishes or aborts.
    async fn release_reservation(&self, reservation_id: &str);
}

/// RAII lease releasing a reserved `concurrent_turns` slot on explicit completion or drop/abort.
pub(crate) struct TurnReservationLease {
    guard: std::sync::Arc<dyn TenantGovernanceGuard>,
    reservation_id: Option<String>,
}

impl TurnReservationLease {
    pub(crate) fn new(
        guard: std::sync::Arc<dyn TenantGovernanceGuard>,
        reservation_id: String,
    ) -> Self {
        Self {
            guard,
            reservation_id: Some(reservation_id),
        }
    }

    /// Deterministically release the reservation before returning a unary HTTP response so
    /// back-to-back client turns do not race against a detached `Drop` spawn.
    pub(crate) async fn release(mut self) {
        if let Some(res_id) = self.reservation_id.take() {
            self.guard.release_reservation(&res_id).await;
        }
    }
}

impl Drop for TurnReservationLease {
    fn drop(&mut self) {
        if let Some(res_id) = self.reservation_id.take() {
            let guard = std::sync::Arc::clone(&self.guard);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    guard.release_reservation(&res_id).await;
                });
            }
        }
    }
}

/// Returns true when a dynamic plugin route starts a billable/concurrent agent turn.
/// Matches exact 3-segment routes `/sessions/{id}/{messages|turns|turn|run}` (trailing-slash safe).
pub(crate) fn is_turn_admission_route(plugin_id: &str, method: &str, relative_path: &str) -> bool {
    if plugin_id != "agistack.agent-runtime" || method != "POST" {
        return false;
    }
    let trimmed = relative_path.trim_matches('/');
    let mut parts = trimmed.split('/');
    let (Some("sessions"), Some(sid), Some(leaf), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !sid.is_empty() && matches!(leaf, "messages" | "turns" | "turn" | "run")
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, RwLock};

    use agistack_plugins::PluginManager;
    use agistack_runtime::{
        route_handler, DeclaredPermission, HostKernel, PluginFactory, PluginHttpResponse,
        PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, RouteAuthMode, RuntimeResult,
        ScopedHostApi, ZeroPrivilegePlugin,
    };
    use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole, TenantUserStore};
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use serde_json::json;
    use tower::ServiceExt;

    use crate::governance::{
        is_turn_admission_route, requires_cloud_platform_superadmin, GovernanceDenial,
        TenantGovernanceGuard,
    };
    use crate::tests::NoopWasmJsExecutor;
    use crate::{build_router, ApiState};

    struct FakeGuard {
        suspended: RwLock<BTreeSet<String>>,
        max_turns: usize,
        active_turns: AtomicUsize,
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

        async fn reserve_concurrent_turn(
            &self,
            tenant_id: &str,
            _resource_ref: &str,
            _idempotency_key: &str,
        ) -> Result<String, GovernanceDenial> {
            let prev = self.active_turns.fetch_add(1, Ordering::SeqCst);
            if prev >= self.max_turns {
                self.active_turns.fetch_sub(1, Ordering::SeqCst);
                return Err(GovernanceDenial::QuotaExceeded(format!(
                    "tenant '{tenant_id}' exceeded concurrent_turns limit {}",
                    self.max_turns
                )));
            }
            Ok(format!("res_{prev}"))
        }

        async fn release_reservation(&self, _reservation_id: &str) {
            self.active_turns.fetch_sub(1, Ordering::SeqCst);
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
    fn route_matchers_cover_messages_turns_and_trailing_slashes() {
        assert!(is_turn_admission_route(
            "agistack.agent-runtime",
            "POST",
            "/sessions/s1/messages"
        ));
        assert!(is_turn_admission_route(
            "agistack.agent-runtime",
            "POST",
            "/sessions/s1/messages/"
        ));
        assert!(is_turn_admission_route(
            "agistack.agent-runtime",
            "POST",
            "/sessions/s1/turns"
        ));
        assert!(!is_turn_admission_route(
            "agistack.agent-runtime",
            "GET",
            "/sessions/s1/messages"
        ));
        assert!(!is_turn_admission_route(
            "agistack.agent-runtime",
            "POST",
            "/sessions/s1/nested/messages"
        ));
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
    async fn governance_guard_blocks_suspended_tenants_enforces_messages_quota_and_releases_synchronously(
    ) {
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
            max_turns: 0,
            active_turns: AtomicUsize::new(0),
        });
        let secret = b"test-host-jwt-secret-key-at-least-32-chars".to_vec();
        let state = ApiState::new("cloud", kernel.clone(), pm.clone(), identity.clone())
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

        // Active tenant-alpha hitting max_turns=0 -> 429 Too Many Requests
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
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);

        // With max_turns=1, sequential unary turns deterministically release before returning 200.
        let guard_one = Arc::new(FakeGuard {
            suspended: RwLock::new(BTreeSet::new()),
            max_turns: 1,
            active_turns: AtomicUsize::new(0),
        });
        let app_one = build_router(
            ApiState::new("cloud", kernel, pm, identity)
                .with_require_auth(true)
                .with_jwt_secret(secret)
                .with_governance_guard(Arc::clone(&guard_one) as Arc<dyn TenantGovernanceGuard>),
            None,
        );
        for _ in 0..3 {
            let resp = app_one
                .clone()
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
            assert_eq!(guard_one.active_turns.load(Ordering::SeqCst), 0);
        }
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
            max_turns: 4,
            active_turns: AtomicUsize::new(0),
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
}
