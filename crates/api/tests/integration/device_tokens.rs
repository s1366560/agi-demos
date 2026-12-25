//! Integration tests for revocable `as_dev_` Cloud-Edge device tokens, role capping,
//! RBAC isolation, membership demotion invalidation, and automatic revocation on device forget.

use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_runtime::{
    EventEnvelope, HostKernel, JsExecOutcome, JsExecRequest, JsToolInvoker, PrincipalContext,
    RuntimeError, RuntimeResult, WasmJsExecutorPort,
};
use agistack_vault_auth::{TenantRole, TenantUserStore};
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

struct NoopWasmJsExecutor;

#[async_trait]
impl WasmJsExecutorPort for NoopWasmJsExecutor {
    async fn execute(
        &self,
        _request: &JsExecRequest,
        _invoker: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome> {
        Err(RuntimeError::Other("noop".into()))
    }

    fn validate_js_syntax(&self, _source: &str) -> RuntimeResult<()> {
        Ok(())
    }
}

async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn login(app: &axum::Router, email: &str, password: &str, tenant_id: &str) -> String {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "email": email, "password": password, "tenant_id": tenant_id })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    json_body(resp).await["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn device_token_lifecycle_caps_role_enforces_membership_and_revokes_on_forget() {
    let dir = std::env::temp_dir().join(format!("agistack-api-devtok-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant("acme", "Acme").unwrap();
    identity.ensure_tenant("other", "Other").unwrap();

    let (member_user, _) = identity
        .create_user(
            "member@acme.io",
            "Member",
            "pass1234",
            "acme",
            TenantRole::Member,
        )
        .unwrap();
    let (_owner_user, _) = identity
        .create_user(
            "owner@acme.io",
            "Owner",
            "pass1234",
            "acme",
            TenantRole::Superadmin,
        )
        .unwrap();
    let (_viewer_user, _) = identity
        .create_user(
            "viewer@acme.io",
            "Viewer",
            "pass1234",
            "acme",
            TenantRole::Viewer,
        )
        .unwrap();
    let (_other_user, _) = identity
        .create_user(
            "outsider@other.io",
            "Outsider",
            "pass1234",
            "other",
            TenantRole::Member,
        )
        .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), pm, Arc::clone(&identity))
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);

    let member_jwt = login(&app, "member@acme.io", "pass1234", "acme").await;
    let owner_jwt = login(&app, "owner@acme.io", "pass1234", "acme").await;
    let viewer_jwt = login(&app, "viewer@acme.io", "pass1234", "acme").await;
    let other_jwt = login(&app, "outsider@other.io", "pass1234", "other").await;

    // 1. Viewer cannot mint device tokens (403 Forbidden).
    let viewer_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {viewer_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"device_id":"dev-viewer"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(viewer_mint.status(), StatusCode::FORBIDDEN);

    // 2. Superadmin/Owner minting as_dev_ MUST have role strictly capped at "member"!
    let owner_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {owner_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"device_id":"dev-owner","device_name":"Owner Laptop"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner_mint.status(), StatusCode::OK);
    let owner_dev = json_body(owner_mint).await;
    assert_eq!(owner_dev["role"], "member");
    let owner_dev_tok = owner_dev["token"].as_str().unwrap().to_string();
    assert!(owner_dev_tok.starts_with("as_dev_"));

    // Owner's device token CANNOT perform tenant-admin/superadmin actions (POST /api/v1/tenants -> 403).
    let admin_attempt = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tenants")
                .header("authorization", format!("Bearer {owner_dev_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"id":"evil","name":"Evil"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin_attempt.status(), StatusCode::FORBIDDEN);

    // 3. Regular member can mint as_dev_, call /auth/me, and mint /ws/ticket.
    let member_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {member_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"device_id":"dev-mem-1","device_name":"Member Mac"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_mint.status(), StatusCode::OK);
    let member_dev = json_body(member_mint).await;
    let member_key_id = member_dev["key_id"].as_str().unwrap().to_string();
    let member_dev_tok = member_dev["token"].as_str().unwrap().to_string();
    assert_eq!(member_dev["role"], "member");
    assert!(member_dev_tok.starts_with("as_dev_"));

    let me_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", format!("Bearer {member_dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(me_resp.status(), StatusCode::OK);
    let me_body = json_body(me_resp).await;
    assert_eq!(me_body["user_id"], member_user.id);
    assert_eq!(me_body["tenant_id"], "acme");
    assert_eq!(me_body["role"], "member");

    let ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ws/ticket")
                .header("authorization", format!("Bearer {member_dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    assert!(json_body(ticket_resp).await["ticket"].as_str().is_some());

    // 4. Cross-tenant outsider cannot revoke member's device token (404).
    let cross_revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/auth/device-tokens/{member_key_id}"))
                .header("authorization", format!("Bearer {other_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_revoke.status(), StatusCode::NOT_FOUND);

    // 5. Demoting user to Viewer immediately invalidates member's as_dev_ token (401).
    identity
        .assign_membership("acme", &member_user.id, TenantRole::Viewer)
        .unwrap();
    let after_demote = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", format!("Bearer {member_dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_demote.status(), StatusCode::UNAUTHORIZED);

    // Restore membership to Member so we can test explicit revocation & forget auto-revocation.
    identity
        .assign_membership("acme", &member_user.id, TenantRole::Member)
        .unwrap();
    let restored_me = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", format!("Bearer {member_dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(restored_me.status(), StatusCode::OK);

    // 6. Explicit DELETE /api/v1/auth/device-tokens/{id} revokes immediately -> 401.
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/auth/device-tokens/{member_key_id}"))
                .header("authorization", format!("Bearer {member_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let post_del = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", format!("Bearer {member_dev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post_del.status(), StatusCode::UNAUTHORIZED);

    // 7. `cloud_edge.device.changed` (`action: "forgotten"`) auto-revokes as_dev_ tokens!
    let mint_again = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {member_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"device_id":"dev-forget-me"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mint_again.status(), StatusCode::OK);
    let forget_tok = json_body(mint_again).await["token"]
        .as_str()
        .unwrap()
        .to_string();

    let forget_principal = PrincipalContext {
        tenant_id: "acme".into(),
        user_id: member_user.id.clone(),
        email: member_user.email.clone(),
        role: "member".into(),
        permissions: Default::default(),
        auth_method: "jwt".into(),
    };
    kernel
        .events()
        .publish(EventEnvelope::new(
            "cloud_edge.device.changed",
            "agistack.cloud-edge",
            &forget_principal,
            json!({ "action": "forgotten", "device_id": "dev-forget-me" }),
        ))
        .await;

    let post_forget = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ws/ticket")
                .header("authorization", format!("Bearer {forget_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        post_forget.status(),
        StatusCode::UNAUTHORIZED,
        "forgotten device event must immediately revoke as_dev_ token"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn device_token_routes_enforce_token_kind_revocation_isolation_and_block_lateral_minting() {
    let dir =
        std::env::temp_dir().join(format!("agistack-api-devtok-rbac-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant("acme", "Acme").unwrap();

    let (exadmin_user, _) = identity
        .create_user(
            "exadmin@acme.io",
            "ExAdmin",
            "pass1234",
            "acme",
            TenantRole::Admin,
        )
        .unwrap();
    let (_member_user, _) = identity
        .create_user(
            "member@acme.io",
            "Member",
            "pass1234",
            "acme",
            TenantRole::Member,
        )
        .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), pm, Arc::clone(&identity))
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);

    let admin_jwt = login(&app, "exadmin@acme.io", "pass1234", "acme").await;
    let member_jwt = login(&app, "member@acme.io", "pass1234", "acme").await;

    // HIGH-3: Admin mints an as_sk_ tenant API key, then is demoted to viewer.
    let api_key_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/api-keys")
                .header("authorization", format!("Bearer {admin_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"label":"ci-admin-key","role":"admin"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api_key_resp.status(), StatusCode::OK);
    let api_key_body = json_body(api_key_resp).await;
    let api_key_id = api_key_body["key_id"].as_str().unwrap().to_string();
    let api_key_secret = api_key_body["plaintext_key"].as_str().unwrap().to_string();

    // Member mints an as_dev_ token.
    let dev_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {member_jwt}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"device_id":"dev-lat-A"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dev_resp.status(), StatusCode::OK);
    let dev_body = json_body(dev_resp).await;
    let dev_key_id = dev_body["key_id"].as_str().unwrap().to_string();
    let dev_token_a = dev_body["token"].as_str().unwrap().to_string();

    // Admin DELETE /api/v1/auth/api-keys/{dev_key_id} MUST return 404 and leave as_dev_ valid.
    let wrong_del_dev = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/auth/api-keys/{dev_key_id}"))
                .header("authorization", format!("Bearer {admin_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_del_dev.status(), StatusCode::NOT_FOUND);

    // Demote exadmin to viewer and log in as viewer.
    identity
        .assign_membership("acme", &exadmin_user.id, TenantRole::Viewer)
        .unwrap();
    let viewer_jwt = login(&app, "exadmin@acme.io", "pass1234", "acme").await;

    // Viewer DELETE /api/v1/auth/device-tokens/{api_key_id} MUST return 404 (not revoke as_sk_!).
    let cross_kind_del = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/auth/device-tokens/{api_key_id}"))
                .header("authorization", format!("Bearer {viewer_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_kind_del.status(), StatusCode::NOT_FOUND);

    // Restore admin role to confirm the as_sk_ key was never revoked.
    identity
        .assign_membership("acme", &exadmin_user.id, TenantRole::Admin)
        .unwrap();
    let api_key_still_valid = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/auth/me")
                .header("authorization", format!("Bearer {api_key_secret}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api_key_still_valid.status(), StatusCode::OK);

    // HIGH-4: Using as_dev_A to mint as_dev_B for another device MUST be rejected with 403 Forbidden.
    let lateral_mint = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/device-tokens")
                .header("authorization", format!("Bearer {dev_token_a}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"device_id":"dev-lat-B"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lateral_mint.status(), StatusCode::FORBIDDEN);

    // Self-revocation via DELETE /api/v1/auth/device-tokens/{id} using as_dev_A MUST still work!
    let self_revoke = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/auth/device-tokens/{dev_key_id}"))
                .header("authorization", format!("Bearer {dev_token_a}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(self_revoke.status(), StatusCode::OK);

    let _ = std::fs::remove_dir_all(&dir);
}
