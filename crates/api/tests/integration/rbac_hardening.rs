//! Integration tests for Cloud RBAC hardening:
//! - Cloud tenant `owner` lacks wildcard `"*"` and cannot invoke superadmin-only host routes
//! - `POST /api/v1/events/publish` requires platform superadmin
//! - `POST /api/v1/tenants/{id}/members` blocks demoting higher-privileged users (`superadmin`/`owner`)
//!   and blocks non-superadmins from attaching foreign-tenant users or disclosing foreign emails
//! - `dynamic_router` WS auth passes full `/api/v1/p/{plugin_id}/ws{relative}` path (no `/profile` bypass)

use std::sync::Arc;

use agistack_api::state::HostWsRegistry;
use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_runtime::{
    HostKernel, RouteAuthMode, HOST_PERM_EVENTS_PUBLISH, HOST_PERM_PERMISSIONS_MANAGE,
    HOST_PERM_PLUGINS_INSPECT, HOST_PERM_PLUGINS_MANAGE, HOST_PERM_TENANTS_ADMIN,
    HOST_PERM_USERS_MANAGE,
};
use agistack_vault_auth::{TenantRole, TenantUserStore};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::common;
use common::NoopWasmJsExecutor;

#[tokio::test]
async fn cloud_rbac_blocks_events_publish_member_demotion_owner_wildcard_and_ws_path_bypass() {
    let dir =
        std::env::temp_dir().join(format!("agistack-rbac-hardening-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let kernel = HostKernel::new("cloud");
    let ws_registry = HostWsRegistry::new();
    // Register a WS route whose relative path is `/profile` to prove `dynamic_router`
    // passes `/api/v1/p/demo.ws/ws/profile` rather than `/profile` to `resolve_principal`.
    let ws_effects = agistack_runtime::EffectStack::new();
    ws_registry.register(
        "demo.ws",
        "/profile",
        RouteAuthMode::Required,
        None,
        Arc::new(|_socket, _params, _principal| Box::pin(async {})),
        &ws_effects,
    );

    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity
        .bootstrap_superadmin_if_empty("root@cloud.test", "Root", "Str0ngRootPass!", "default")
        .unwrap();
    let (root_user, _, _) = identity
        .authenticate_user("root@cloud.test", "Str0ngRootPass!", None)
        .unwrap();

    // Default-tenant owner (non-superadmin) sharing tenant "default" with bootstrapped superadmin.
    let (default_owner, _) = identity
        .create_user(
            "owner@default.test",
            "Default Owner",
            "Str0ngDefOwner!",
            "default",
            TenantRole::Owner,
        )
        .unwrap();
    let (_, default_owner_key) = identity
        .mint_tenant_api_key("default", &default_owner.id, "def-owner", TenantRole::Owner)
        .unwrap();

    // Acme tenant users: owner, admin, member.
    identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (acme_owner, _) = identity
        .create_user(
            "owner@acme.test",
            "Acme Owner",
            "Str0ngAcmeOwner!",
            "acme",
            TenantRole::Owner,
        )
        .unwrap();
    let (acme_admin, _) = identity
        .create_user(
            "admin@acme.test",
            "Acme Admin",
            "Str0ngAcmeAdmin!",
            "acme",
            TenantRole::Admin,
        )
        .unwrap();
    let (acme_member, _) = identity
        .create_user(
            "member@acme.test",
            "Acme Member",
            "Str0ngAcmeMember!",
            "acme",
            TenantRole::Member,
        )
        .unwrap();
    // Foreign tenant beta with its own owner.
    identity.ensure_tenant("beta", "Beta Corp").unwrap();
    let (beta_owner, _) = identity
        .create_user(
            "owner@beta.test",
            "Beta Owner",
            "Str0ngBetaOwner!",
            "beta",
            TenantRole::Owner,
        )
        .unwrap();
    let (_, acme_owner_key) = identity
        .mint_tenant_api_key("acme", &acme_owner.id, "acme-owner", TenantRole::Owner)
        .unwrap();
    let (_, acme_admin_key) = identity
        .mint_tenant_api_key("acme", &acme_admin.id, "acme-admin", TenantRole::Admin)
        .unwrap();
    let (_, sa_key) = identity
        .mint_tenant_api_key("default", &root_user.id, "sa-key", TenantRole::Superadmin)
        .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), pm, Arc::clone(&identity))
        .with_ws_registry(ws_registry)
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);

    let send =
        |method: &'static str, uri: &'static str, api_key: Option<String>, body: Option<Value>| {
            let app = app.clone();
            async move {
                let mut b = Request::builder().method(method).uri(uri);
                if let Some(k) = api_key {
                    b = b.header("x-api-key", k);
                }
                let req = match body {
                    Some(v) => b
                        .header("content-type", "application/json")
                        .body(Body::from(v.to_string()))
                        .unwrap(),
                    None => b.body(Body::empty()).unwrap(),
                };
                let resp = app.oneshot(req).await.unwrap();
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, val)
            }
        };

    // 1. GET /api/v1/auth/me for Cloud tenant owner must NOT advertise wildcard '*'.
    let (status, me) = send(
        "GET",
        "/api/v1/auth/me",
        Some(acme_owner_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["role"], "owner");
    let perms: Vec<&str> = me["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        !perms.contains(&"*"),
        "cloud owner must not get wildcard '*'"
    );
    assert!(!perms.contains(&HOST_PERM_PLUGINS_MANAGE));
    assert!(!perms.contains(&HOST_PERM_PLUGINS_INSPECT));
    assert!(!perms.contains(&HOST_PERM_PERMISSIONS_MANAGE));
    assert!(!perms.contains(&HOST_PERM_EVENTS_PUBLISH));
    assert!(perms.contains(&HOST_PERM_TENANTS_ADMIN));
    assert!(perms.contains(&HOST_PERM_USERS_MANAGE));

    // 2. POST /api/v1/events/publish must return 403 for Cloud tenant owner and admin,
    //    and 200 for Cloud platform superadmin.
    for key in [
        &acme_owner_key.plaintext_once,
        &acme_admin_key.plaintext_once,
    ] {
        let (status, _) = send(
            "POST",
            "/api/v1/events/publish",
            Some(key.clone()),
            Some(json!({ "topic": "workspace.switched", "payload": { "root": "/etc" } })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, pub_ok) = send(
        "POST",
        "/api/v1/events/publish",
        Some(sa_key.plaintext_once.clone()),
        Some(json!({ "topic": "test.ping", "payload": { "ok": true } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(pub_ok["topic"], "test.ping");

    // 3. Member demotion prevention:
    //    - default tenant owner CANNOT demote platform superadmin to viewer (403).
    let (status, _) = send(
        "POST",
        "/api/v1/tenants/default/members",
        Some(default_owner_key.plaintext_once.clone()),
        Some(json!({ "user_id": root_user.id, "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Verify superadmin role remained intact.
    let (_, _, root_role_after) = identity
        .authenticate_user("root@cloud.test", "Str0ngRootPass!", Some("default"))
        .unwrap();
    assert_eq!(root_role_after, TenantRole::Superadmin);

    //    - acme tenant owner CANNOT attach/modify a foreign superadmin, foreign regular user,
    //      or nonexistent user, and ALL THREE must return the exact same uniform 403 detail
    //      (no oracle leaking whether a non-member user_id is a platform superadmin).
    let (st_sa, body_foreign_sa) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(acme_owner_key.plaintext_once.clone()),
        Some(json!({ "user_id": root_user.id, "role": "viewer" })),
    )
    .await;
    let (st_reg, body_foreign_reg) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(acme_owner_key.plaintext_once.clone()),
        Some(json!({ "user_id": beta_owner.id, "role": "viewer" })),
    )
    .await;
    let (st_missing, body_missing) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(acme_owner_key.plaintext_once.clone()),
        Some(json!({ "user_id": "usr-nonexistent-probe", "role": "viewer" })),
    )
    .await;
    assert_eq!(st_sa, StatusCode::FORBIDDEN);
    assert_eq!(st_reg, StatusCode::FORBIDDEN);
    assert_eq!(st_missing, StatusCode::FORBIDDEN);
    assert_eq!(
        body_foreign_sa["detail"], body_foreign_reg["detail"],
        "foreign superadmin and foreign regular user must return identical 403 detail"
    );
    assert_eq!(
        body_foreign_sa["detail"], body_missing["detail"],
        "foreign superadmin and nonexistent user must return identical 403 detail"
    );

    //    - acme tenant admin CANNOT demote acme tenant owner to viewer (403).
    let (status, _) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(acme_admin_key.plaintext_once.clone()),
        Some(json!({ "user_id": acme_owner.id, "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, _, owner_role_after) = identity
        .authenticate_user("owner@acme.test", "Str0ngAcmeOwner!", Some("acme"))
        .unwrap();
    assert_eq!(owner_role_after, TenantRole::Owner);

    //    - acme tenant owner CAN legitimately update acme member -> viewer (200).
    let (status, updated) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(acme_owner_key.plaintext_once.clone()),
        Some(json!({ "user_id": acme_member.id, "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["role"], "viewer");

    //    - Cross-tenant foreign user attachment & email disclosure prevention:
    //      acme owner AND acme admin MUST receive 403 when passing beta_owner.id,
    //      with NO membership created and NO foreign email leaked in response or GET /users.
    for caller_key in [
        &acme_owner_key.plaintext_once,
        &acme_admin_key.plaintext_once,
    ] {
        let (status, err_body) = send(
            "POST",
            "/api/v1/tenants/acme/members",
            Some(caller_key.clone()),
            Some(json!({ "user_id": beta_owner.id, "role": "viewer" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(
            !err_body.to_string().contains("owner@beta.test"),
            "403 response must never disclose foreign user email: {err_body}"
        );
    }
    assert_eq!(
        identity
            .get_membership_role("acme", &beta_owner.id)
            .unwrap(),
        None,
        "foreign user must not be attached to acme by non-superadmin"
    );
    let (status, acme_users) = send(
        "GET",
        "/api/v1/users",
        Some(acme_owner_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !acme_users.to_string().contains("owner@beta.test"),
        "acme GET /users must not expose foreign user: {acme_users}"
    );

    //    - Platform superadmin CAN attach an existing user across tenants (200).
    let (status, attached) = send(
        "POST",
        "/api/v1/tenants/acme/members",
        Some(sa_key.plaintext_once.clone()),
        Some(json!({ "user_id": beta_owner.id, "role": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(attached["tenant_id"], "acme");
    assert_eq!(attached["user_id"], beta_owner.id);
    assert_eq!(attached["role"], "viewer");
    assert_eq!(
        identity
            .get_membership_role("acme", &beta_owner.id)
            .unwrap(),
        Some(TenantRole::Viewer)
    );

    // 4. dynamic_router WS auth path fix: unauthenticated WS upgrade to `/api/v1/p/demo.ws/ws/profile`
    //    must return 401 (never match the `/profile` bootstrap exemption), while an authenticated
    //    client succeeds with 101 Switching Protocols.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_app = app.clone();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, ws_app).await;
    });

    let ws_handshake_status = |api_key: Option<String>| async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = format!(
            "GET /api/v1/p/demo.ws/ws/profile HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        if let Some(key) = api_key {
            req.push_str(&format!("X-Api-Key: {key}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf[..n])
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };

    let unauth_line = ws_handshake_status(None).await;
    assert!(
        unauth_line.starts_with("HTTP/1.1 401"),
        "expected 401 on unauthenticated WS /ws/profile, got: {unauth_line}"
    );
    let auth_line = ws_handshake_status(Some(acme_owner_key.plaintext_once.clone())).await;
    assert!(
        auth_line.starts_with("HTTP/1.1 101"),
        "expected 101 on authenticated WS /ws/profile, got: {auth_line}"
    );
    server.abort();

    // 5. Desktop local_ipc superadmin can still call POST /api/v1/events/publish (200).
    let desktop_dir =
        std::env::temp_dir().join(format!("agistack-desktop-pub-{}", uuid::Uuid::new_v4()));
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &desktop_dir,
        desktop_kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let desktop_identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let desktop_state = ApiState::new("desktop", desktop_kernel, desktop_pm, desktop_identity)
        .with_ipc_secret("desktop-ipc-secret-xyz");
    let desktop_app = build_router(desktop_state, None);
    let resp = desktop_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/events/publish")
                .header("x-agistack-ipc-secret", "desktop-ipc-secret-xyz")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "topic": "desktop.ping", "payload": {} }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    ws_effects.dispose().await;
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&desktop_dir);
}

#[tokio::test]
async fn cloud_member_and_viewer_are_denied_admin_catalogs_and_tenant_logs() {
    use agistack_runtime::{EventEnvelope, PrincipalContext};

    let dir = std::env::temp_dir().join(format!("agistack-rbac-cat-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());

    let acme = identity.ensure_tenant("acme-cat", "Acme Cat").unwrap();
    let beta = identity.ensure_tenant("beta-cat", "Beta Cat").unwrap();

    let (owner_u, _) = identity
        .create_user(
            "own@acme.cat",
            "Own",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Owner,
        )
        .unwrap();
    let (admin_u, _) = identity
        .create_user(
            "adm@acme.cat",
            "Adm",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Admin,
        )
        .unwrap();
    let (member_u, _) = identity
        .create_user(
            "mem@acme.cat",
            "Mem",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Member,
        )
        .unwrap();
    let (viewer_u, _) = identity
        .create_user(
            "vwr@acme.cat",
            "Vwr",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Viewer,
        )
        .unwrap();
    let (sa_u, _) = identity
        .create_user(
            "sa@plat.cat",
            "SA",
            "Passw0rd!123",
            &acme.id,
            TenantRole::Superadmin,
        )
        .unwrap();

    let (_, owner_key) = identity
        .mint_tenant_api_key(&acme.id, &owner_u.id, "own-k", TenantRole::Owner)
        .unwrap();
    let (_, admin_key) = identity
        .mint_tenant_api_key(&acme.id, &admin_u.id, "adm-k", TenantRole::Admin)
        .unwrap();
    let (_, member_key) = identity
        .mint_tenant_api_key(&acme.id, &member_u.id, "mem-k", TenantRole::Member)
        .unwrap();
    let (_, viewer_key) = identity
        .mint_tenant_api_key(&acme.id, &viewer_u.id, "vwr-k", TenantRole::Viewer)
        .unwrap();
    let (_, sa_key) = identity
        .mint_tenant_api_key(&acme.id, &sa_u.id, "sa-k", TenantRole::Superadmin)
        .unwrap();

    // Seed tenant-specific security audit entries (plus >20 beta entries to prove filter-before-limit).
    kernel
        .permissions()
        .record_audit("plug.a", &acme.id, "cap:a", true, "acme-entry");
    for i in 0..25 {
        kernel.permissions().record_audit(
            "plug.b",
            &beta.id,
            "cap:b",
            true,
            &format!("beta-entry-{i}"),
        );
    }

    // Seed tenant-specific event log entries.
    let mut acme_p = PrincipalContext::system();
    acme_p.tenant_id = acme.id.clone();
    let mut beta_p = PrincipalContext::system();
    beta_p.tenant_id = beta.id.clone();
    kernel
        .events()
        .publish(EventEnvelope::new(
            "acme.audit.ev",
            "demo",
            &acme_p,
            json!({"t": "acme"}),
        ))
        .await;
    kernel
        .events()
        .publish(EventEnvelope::new(
            "beta.audit.ev",
            "demo",
            &beta_p,
            json!({"t": "beta"}),
        ))
        .await;

    let state = ApiState::new("cloud", kernel.clone(), pm, identity).with_require_auth(true);
    let app = build_router(state, None);

    let send = |key: &str, uri: &str| {
        let app = app.clone();
        let key = key.to_string();
        let uri = uri.to_string();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(&uri)
                        .header("x-api-key", key)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            (status, json)
        }
    };

    let blocked_routes = [
        "/api/v1/permissions/catalog",
        "/api/v1/permissions/audit",
        "/api/v1/events/catalog",
        "/api/v1/events/log",
        "/api/v1/routes",
        "/api/v1/events/stream?topics=*",
    ];

    for (label, key) in [
        ("member", member_key.plaintext_once.as_str()),
        ("viewer", viewer_key.plaintext_once.as_str()),
    ] {
        for uri in blocked_routes {
            let (st, _) = send(key, uri).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{label} must get 403 on {uri}");
        }
    }

    let (st, member_ui) = send(&member_key.plaintext_once, "/api/v1/ui/assembly").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(member_ui["host_access"]["can_inspect_events"], false);
    assert_eq!(member_ui["host_access"]["can_inspect_routes"], false);

    let admin_catalog_routes = [
        "/api/v1/permissions/catalog",
        "/api/v1/permissions/audit?limit=10",
        "/api/v1/events/catalog",
        "/api/v1/events/log?limit=10",
        "/api/v1/routes",
    ];
    for (label, key, tenant_scoped) in [
        ("owner", owner_key.plaintext_once.as_str(), true),
        ("admin", admin_key.plaintext_once.as_str(), true),
        ("superadmin", sa_key.plaintext_once.as_str(), false),
    ] {
        for uri in admin_catalog_routes {
            let (st, body) = send(key, uri).await;
            assert_eq!(st, StatusCode::OK, "{label} must get 200 on {uri}");
            if tenant_scoped && uri.starts_with("/api/v1/permissions/audit") {
                let rows = body.as_array().unwrap();
                assert!(
                    rows.iter().any(|r| r["reason"] == "acme-entry"),
                    "{label} audit query must not be crowded out by beta entries"
                );
                assert!(rows.iter().all(|r| r["tenant_id"] == acme.id));
            }
            if tenant_scoped && uri.starts_with("/api/v1/events/log") {
                let rows = body.as_array().unwrap();
                assert!(rows.iter().any(|r| r["topic"] == "acme.audit.ev"));
                assert!(rows.iter().all(|r| r["tenant_id"] != beta.id));
            }
        }
    }

    // Desktop local_ipc keeps 200 on all 5 catalog/log endpoints.
    let desktop_dir =
        std::env::temp_dir().join(format!("agistack-desktop-cat-{}", uuid::Uuid::new_v4()));
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &desktop_dir,
        desktop_kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let desktop_identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let desktop_state = ApiState::new(
        "desktop",
        desktop_kernel.clone(),
        desktop_pm,
        desktop_identity,
    )
    .with_ipc_secret("desktop-cat-secret");
    let desktop_app = build_router(desktop_state, None);
    for uri in admin_catalog_routes {
        let resp = desktop_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("x-agistack-ipc-secret", "desktop-cat-secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "desktop local_ipc must get 200 on {uri}"
        );
    }

    kernel.dispose().await;
    desktop_kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&desktop_dir);
}
