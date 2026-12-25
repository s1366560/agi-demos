use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_runtime::HostKernel;
use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole, TenantUserStore};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::common;
use common::NoopWasmJsExecutor;

fn sign_jwt(state: &ApiState, user_id: &str, email: &str, role: TenantRole, sid: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = sign_session_token(
        &AuthClaims {
            user_id: user_id.into(),
            tenant_id: "default".into(),
            email: email.into(),
            role,
            session_id: sid.into(),
            issued_at_secs: now,
            expires_at_secs: now + 3600,
        },
        &state.jwt_secret,
    )
    .unwrap();
    format!("Bearer {token}")
}

#[tokio::test]
async fn sandbox_iframe_asset_ticket_authenticates_iframe_and_revokes_on_logout() {
    let dir = std::env::temp_dir().join(format!(
        "agistack-sandbox-asset-ticket-{}",
        uuid::Uuid::new_v4()
    ));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant("default", "Default").unwrap();
    let (admin, _) = identity
        .create_user(
            "root@cloud.test",
            "Root",
            "Str0ngPassword!",
            "default",
            TenantRole::Superadmin,
        )
        .unwrap();
    let (viewer, _) = identity
        .create_user(
            "viewer@cloud.test",
            "Viewer",
            "Str0ngPassword!",
            "default",
            TenantRole::Viewer,
        )
        .unwrap();

    // Disable remote indexes so curated json-tools installs offline deterministically.
    pm.market()
        .replace_indexes(vec![])
        .expect("clear remote market indexes");

    let state = ApiState::new("cloud", kernel, pm.clone(), identity)
        .with_require_auth(true)
        .with_jwt_secret(b"sandbox-iframe-asset-ticket-test-jwt-secret-0123456789".to_vec());
    let admin_jwt = sign_jwt(
        &state,
        &admin.id,
        &admin.email,
        TenantRole::Superadmin,
        "s-adm",
    );
    let viewer_jwt = sign_jwt(
        &state,
        &viewer.id,
        &viewer.email,
        TenantRole::Viewer,
        "s-view",
    );
    let app = build_router(state, None);

    // Install curated sandbox_iframe plugin (`agistack-plugin-json-tools`).
    let install_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/plugins/install")
                .header(header::AUTHORIZATION, &admin_jwt)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "spec": "agistack-plugin-json-tools" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(install_resp.status(), StatusCode::OK);
    let task: Value = serde_json::from_slice(
        &axum::body::to_bytes(install_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let done = pm
        .tasks()
        .wait_for(task["id"].as_str().unwrap(), 15_000)
        .await
        .unwrap();
    assert_eq!(done.status, agistack_plugins::PluginTaskStatus::Done);

    // 1. Unauthenticated iframe GET must fail closed with 401.
    let unauth_asset = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_asset.status(), StatusCode::UNAUTHORIZED);

    // 2. Unauthenticated asset-ticket mint must fail closed with 401.
    let unauth_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/plugins/agistack-plugin-json-tools/asset-ticket")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_mint.status(), StatusCode::UNAUTHORIZED);

    // 3. Minting for an unknown/inactive plugin returns 404.
    let missing_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/plugins/nonexistent.plugin/asset-ticket")
                .header(header::AUTHORIZATION, &viewer_jwt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_mint.status(), StatusCode::NOT_FOUND);

    // 4. Authenticated viewer mints a scoped HttpOnly SameSite=Strict cookie ticket.
    let mint_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/plugins/agistack-plugin-json-tools/asset-ticket")
                .header(header::AUTHORIZATION, &viewer_jwt)
                .header(header::HOST, "127.0.0.1:18000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mint_resp.status(), StatusCode::NO_CONTENT);
    let set_cookie = mint_resp
        .headers()
        .get(header::SET_COOKIE)
        .expect("asset-ticket must set HttpOnly cookie")
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"), "cookie={set_cookie}");
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "cookie={set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/api/v1/plugins/"),
        "cookie={set_cookie}"
    );
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    // 5. Cookie-only iframe GET succeeds with 200 OK and strict sandbox CSP.
    let iframe_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(iframe_resp.status(), StatusCode::OK);
    let csp = iframe_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("sandbox allow-scripts"), "csp={csp}");

    // 6. Cookie scoped to json-tools must NOT grant access to another plugin's assets.
    let cross_plugin = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/plugins/other.plugin/assets/ui/index.html")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_plugin.status(), StatusCode::UNAUTHORIZED);

    // 7. Logout revokes the ticket so the previously issued cookie returns 401.
    let logout_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ui/leases/logout")
                .header(header::AUTHORIZATION, &viewer_jwt)
                .header(header::HOST, "127.0.0.1:18000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::NO_CONTENT);

    let after_logout = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&dir);
}
