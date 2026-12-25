//! End-to-end HTTP tests for the Pure Host `agistack-api` zero-privilege plugin
//! ecosystem: market search, FIFO install of Schema v2 WASM plugin, dynamic
//! `/api/v1/p/{plugin_id}/*` route invocation, sandboxed UI asset serving,
//! live UI assembly, permission updates, config updates, toggle, and uninstall.

use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_runtime::HostKernel;
use agistack_vault_auth::TenantUserStore;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::common;
use common::NoopWasmJsExecutor;

#[tokio::test]
async fn cloud_multi_tenant_isolation_pre_auth_enum_and_role_escalation_protection() {
    use agistack_vault_auth::TenantRole;

    let dir = std::env::temp_dir().join(format!("agistack-sec-api-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant("acme", "Acme Corp").unwrap();
    identity.ensure_tenant("beta", "Beta Corp").unwrap();

    let (acme_admin, _) = identity
        .create_user(
            "admin@acme.test",
            "Acme Admin",
            "Str0ngAcmePass!",
            "acme",
            TenantRole::Admin,
        )
        .unwrap();
    let (_, _) = identity
        .create_user(
            "secret@beta.test",
            "Beta User",
            "Str0ngBetaPass!",
            "beta",
            TenantRole::Member,
        )
        .unwrap();
    let (_, acme_key) = identity
        .mint_tenant_api_key("acme", &acme_admin.id, "acme-admin-key", TenantRole::Admin)
        .unwrap();

    let state = ApiState::new("cloud", kernel, Arc::clone(&pm), identity)
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);

    let send_authed =
        |method: &'static str, uri: String, key: Option<String>, body: Option<Value>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().method(method).uri(&uri);
                if let Some(k) = key {
                    builder = builder.header("x-api-key", k);
                }
                let payload = if let Some(v) = body {
                    builder = builder.header("content-type", "application/json");
                    Body::from(v.to_string())
                } else {
                    Body::empty()
                };
                let resp = app.oneshot(builder.body(payload).unwrap()).await.unwrap();
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                (status, val)
            }
        };

    // 1. Pre-auth plugin route MUST return 401 (no 404/503 enumeration oracle).
    let (status, _) =
        send_authed("GET", "/api/v1/p/missing-plugin/secret".into(), None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 2. Suffix spoof `/api/v1/p/evil/auth/login` MUST NOT bypass auth.
    let (status, _) = send_authed(
        "POST",
        "/api/v1/p/evil/auth/login".into(),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 3. Cross-tenant membership listing/assignment MUST be forbidden for acme Admin targeting beta.
    let (status, _) = send_authed(
        "GET",
        "/api/v1/tenants/beta/members".into(),
        Some(acme_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = send_authed(
        "POST",
        "/api/v1/tenants/beta/members".into(),
        Some(acme_key.plaintext_once.clone()),
        Some(json!({ "user_id": acme_admin.id, "role": "member" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 4. Role escalation: acme Admin MUST NOT mint an Owner API key even in acme.
    let (status, _) = send_authed(
        "POST",
        "/api/v1/auth/api-keys".into(),
        Some(acme_key.plaintext_once.clone()),
        Some(json!({ "label": "escalate", "role": "owner" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 5. Non-platform tenant Admin MUST NOT create new global tenants or inspect global audit.
    let (status, _) = send_authed(
        "POST",
        "/api/v1/tenants".into(),
        Some(acme_key.plaintext_once.clone()),
        Some(json!({ "id": "rogue", "name": "Rogue" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, audit) = send_authed(
        "GET",
        "/api/v1/permissions/audit".into(),
        Some(acme_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(audit
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["tenant_id"] == "acme"));

    let (status, tenants) = send_authed(
        "GET",
        "/api/v1/tenants".into(),
        Some(acme_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tenant_arr = tenants.as_array().unwrap();
    assert_eq!(tenant_arr.len(), 1);
    assert_eq!(tenant_arr[0]["id"], "acme");

    // 6. Legitimate same-tenant admin ops succeed and never leak beta users or keys.
    let (status, users) = send_authed(
        "GET",
        "/api/v1/users".into(),
        Some(acme_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let user_arr = users.as_array().unwrap();
    assert_eq!(user_arr.len(), 1);
    assert_eq!(user_arr[0]["email"], "admin@acme.test");

    let (status, keys) = send_authed(
        "GET",
        "/api/v1/auth/api-keys".into(),
        Some(acme_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(keys
        .as_array()
        .unwrap()
        .iter()
        .all(|k| k["tenant_id"] == "acme"));

    let (status, _) = send_authed(
        "POST",
        "/api/v1/auth/api-keys".into(),
        Some(acme_key.plaintext_once.clone()),
        Some(json!({ "label": "ci", "role": "member" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_superadmin_plugin_rbac_and_desktop_local_ipc_regression() {
    use agistack_vault_auth::TenantRole;

    let dir = std::env::temp_dir().join(format!("agistack-sa-api-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    pm.replace_indexes(vec![]).unwrap();
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    assert!(identity
        .bootstrap_superadmin_if_empty("root@cloud.test", "Root", "Str0ngRootPass!", "default")
        .unwrap());
    identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (acme_owner, _) = identity
        .create_user(
            "owner@acme.test",
            "Acme Owner",
            "Str0ngOwnerPass!",
            "acme",
            TenantRole::Owner,
        )
        .unwrap();
    let (acme_admin, _) = identity
        .create_user(
            "admin@acme.test",
            "Acme Admin",
            "Str0ngAdminPass!",
            "acme",
            TenantRole::Admin,
        )
        .unwrap();
    let (acme_viewer, _) = identity
        .create_user(
            "viewer@acme.test",
            "Acme Viewer",
            "Str0ngViewerPass!",
            "acme",
            TenantRole::Viewer,
        )
        .unwrap();

    let (_, owner_key) = identity
        .mint_tenant_api_key("acme", &acme_owner.id, "owner-key", TenantRole::Owner)
        .unwrap();
    let (_, admin_key) = identity
        .mint_tenant_api_key("acme", &acme_admin.id, "admin-key", TenantRole::Admin)
        .unwrap();
    let (_, viewer_key) = identity
        .mint_tenant_api_key("acme", &acme_viewer.id, "viewer-key", TenantRole::Viewer)
        .unwrap();

    let state = ApiState::new("cloud", kernel, Arc::clone(&pm), Arc::clone(&identity))
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);

    let send_req = |method: &'static str,
                    uri: &'static str,
                    auth_hdr: Option<String>,
                    api_key: Option<String>,
                    body: Option<Value>| {
        let app = app.clone();
        async move {
            let mut b = Request::builder().method(method).uri(uri);
            if let Some(auth) = auth_hdr {
                b = b.header("authorization", auth);
            }
            if let Some(k) = api_key {
                b = b.header("x-api-key", k);
            }
            let payload = if let Some(v) = body {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            } else {
                Body::empty()
            };
            let resp = app.oneshot(b.body(payload).unwrap()).await.unwrap();
            let status = resp.status();
            let headers = resp.headers().clone();
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, headers, val)
        }
    };

    // 1. Unauthenticated requests to plugin endpoints must return 401.
    for (method, uri, body) in [
        ("GET", "/api/v1/plugins", None),
        ("GET", "/api/v1/plugins/diagnostics", None),
        (
            "POST",
            "/api/v1/plugins/inspect",
            Some(json!({ "spec": "agistack-plugin-json-tools" })),
        ),
        (
            "GET",
            "/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html",
            None,
        ),
    ] {
        let (status, _, _) = send_req(method, uri, None, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }

    let review = json!({
        "plugin_id": "demo.notes", "current_version": "1.0.0", "target_version": "1.1.0",
        "missing_permissions": ["storage:journal:self"], "expected_sha256": "a".repeat(64),
        "previous_signer_key_id": "b".repeat(32), "signer_key_id": "c".repeat(32),
        "review_token": "d".repeat(64),
    });
    let reviewed_update = json!({
        "approved_review": review,
        "target_version": review["target_version"],
        "expected_sha256": review["expected_sha256"],
    });
    // 2. Both tenant Owner and tenant Admin must receive 403 on superadmin assignment,
    // tenant creation, and all global plugin reads and mutations.
    for key in [&owner_key.plaintext_once, &admin_key.plaintext_once] {
        let (status, _, _) = send_req(
            "POST",
            "/api/v1/users",
            None,
            Some(key.clone()),
            Some(json!({
                "email": "esc@acme.test",
                "display_name": "Esc",
                "password": "Str0ngPassword!",
                "tenant_id": "acme",
                "role": "superadmin"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _, _) = send_req(
            "POST",
            "/api/v1/tenants/acme/members",
            None,
            Some(key.clone()),
            Some(json!({ "user_id": acme_viewer.id, "role": "superadmin" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _, _) = send_req(
            "POST",
            "/api/v1/auth/api-keys",
            None,
            Some(key.clone()),
            Some(json!({ "label": "esc", "role": "superadmin" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _, _) = send_req(
            "POST",
            "/api/v1/auth/api-keys",
            None,
            Some(key.clone()),
            Some(json!({ "label": "bad", "role": "not_a_role" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _, _) = send_req(
            "POST",
            "/api/v1/tenants",
            None,
            Some(key.clone()),
            Some(json!({ "id": "rogue", "name": "Rogue" })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let forbidden_plugin_calls = [
            (
                "POST",
                "/api/v1/plugins/install",
                Some(json!({ "spec": "agistack-plugin-json-tools" })),
            ),
            (
                "POST",
                "/api/v1/plugins/agistack-plugin-json-tools/toggle",
                Some(json!({ "enabled": false })),
            ),
            (
                "PUT",
                "/api/v1/plugins/agistack-plugin-json-tools/config",
                Some(json!({ "config": {} })),
            ),
            (
                "PUT",
                "/api/v1/plugins/agistack-plugin-json-tools/permissions",
                Some(json!({ "granted_permissions": [] })),
            ),
            (
                "POST",
                "/api/v1/plugins/agistack-plugin-json-tools/update",
                None,
            ),
            (
                "POST",
                "/api/v1/plugins/updates/preview",
                Some(json!({"plugin_ids": ["demo.notes"]})),
            ),
            (
                "POST",
                "/api/v1/plugins/updates/apply",
                Some(json!({"reviewed_updates": [review]})),
            ),
            (
                "POST",
                "/api/v1/plugins/demo.notes/update",
                Some(reviewed_update.clone()),
            ),
            ("DELETE", "/api/v1/plugins/agistack-plugin-json-tools", None),
            ("POST", "/api/v1/plugins/tasks/t-1/cancel", None),
            ("PUT", "/api/v1/plugins/market/indexes", Some(json!([]))),
            (
                "POST",
                "/api/v1/plugins/exemptions",
                Some(json!({
                    "plugin_id": "demo",
                    "allowed_version": "1.0.0",
                    "accept_risk": true,
                    "reason": "test"
                })),
            ),
            ("DELETE", "/api/v1/plugins/exemptions/demo", None),
            ("DELETE", "/api/v1/plugins/logs", None),
            // 10 host-global reads / inspect / diagnostics / market
            ("GET", "/api/v1/plugins", None),
            (
                "POST",
                "/api/v1/plugins/inspect",
                Some(json!({ "spec": "agistack-plugin-json-tools" })),
            ),
            ("GET", "/api/v1/plugins/tasks", None),
            ("GET", "/api/v1/plugins/tasks/t-1", None),
            ("GET", "/api/v1/plugins/market/indexes", None),
            ("GET", "/api/v1/plugins/market/search?q=json", None),
            (
                "GET",
                "/api/v1/plugins/market/agistack-plugin-json-tools/versions",
                None,
            ),
            ("GET", "/api/v1/plugins/exemptions", None),
            ("GET", "/api/v1/plugins/logs", None),
            ("GET", "/api/v1/plugins/diagnostics", None),
        ];
        for (method, uri, body) in forbidden_plugin_calls {
            let (status, _, _) = send_req(method, uri, None, Some(key.clone()), body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "tenant non-superadmin must be forbidden on {method} {uri}"
            );
        }
    }

    // 3. Bootstrapped Cloud superadmin logs in -> JWT + minted superadmin API key succeed.
    let (status, _, login) = send_req(
        "POST",
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "email": "root@cloud.test", "password": "Str0ngRootPass!" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(login["role"], "superadmin");
    let sa_bearer = format!("Bearer {}", login["token"].as_str().unwrap());

    let (status, _, _) = send_req(
        "POST",
        "/api/v1/tenants",
        Some(sa_bearer.clone()),
        None,
        Some(json!({ "id": "gamma", "name": "Gamma Inc" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, all_tenants) = send_req(
        "GET",
        "/api/v1/tenants",
        Some(sa_bearer.clone()),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(all_tenants.as_array().unwrap().len() >= 3);

    let (status, _, minted_sa) = send_req(
        "POST",
        "/api/v1/auth/api-keys",
        Some(sa_bearer.clone()),
        None,
        Some(json!({ "label": "sa-automation", "role": "superadmin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(minted_sa["role"], "superadmin");
    let sa_api_key = minted_sa["plaintext_key"].as_str().unwrap().to_string();

    // A missing body still requests ordinary updates. An explicit review must
    // never fall through to that path when forged or mixed with a selection.
    let post = |uri, body| send_req("POST", uri, None, Some(sa_api_key.clone()), body);
    let apply = "/api/v1/plugins/updates/apply";
    let preview = "/api/v1/plugins/updates/preview";
    for body in [None, Some(json!({"plugin_ids": []}))] {
        let (status, _, tasks) = post(apply, body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(tasks, json!([]));
    }
    for body in [
        json!({}),
        json!({"plugin_ids": [], "reviewed_updates": [review]}),
    ] {
        let (status, _, _) = post(preview, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (status, _, _) = post(preview, Some(json!({"plugin_ids": ["demo.notes"]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = post(apply, Some(json!({"reviewed_updates": null}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    for body in [
        json!({"reviewed_updates": [review]}),
        json!({"plugin_ids": [], "reviewed_updates": [review]}),
    ] {
        let (status, _, _) = post(apply, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let single = "/api/v1/plugins/demo.notes/update";
    for body in [
        json!({"approved_review": null}),
        json!({"reviewed_updates": [review]}),
    ] {
        let (status, _, _) = post(single, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (status, _, _) = post(single, Some(reviewed_update.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, err) = post(
        "/api/v1/plugins/demo.other/update",
        Some(reviewed_update.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "update does not match the reviewed release");
    for (field, value) in [
        ("target_version", Value::Null),
        ("expected_sha256", Value::Null),
        ("target_version", json!("1.0.1")),
        ("expected_sha256", json!("f".repeat(64))),
        ("session_document_migration", json!("e".repeat(64))),
        ("ui_module_migration", json!("e".repeat(64))),
    ] {
        let mut body = reviewed_update.clone();
        body[field] = value;
        let (status, _, err) = post(single, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(err["error"], "update does not match the reviewed release");
    }
    assert!(pm.tasks().list().is_empty());

    for uri in [
        "/api/v1/plugins",
        "/api/v1/plugins/diagnostics",
        "/api/v1/plugins/logs",
        "/api/v1/plugins/tasks",
        "/api/v1/plugins/exemptions",
    ] {
        let (status, _, _) = send_req("GET", uri, None, Some(sa_api_key.clone()), None).await;
        assert_eq!(status, StatusCode::OK, "superadmin GET {uri}");
    }

    let (status, _, _) = send_req(
        "POST",
        "/api/v1/plugins/inspect",
        None,
        Some(sa_api_key.clone()),
        Some(json!({ "spec": "agistack-plugin-json-tools" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, install_task) = send_req(
        "POST",
        "/api/v1/plugins/install",
        Some(sa_bearer.clone()),
        None,
        Some(json!({ "spec": "agistack-plugin-json-tools" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let done = pm
        .tasks()
        .wait_for(install_task["id"].as_str().unwrap(), 90_000)
        .await
        .unwrap();
    assert_eq!(
        format!("{:?}", done.status).to_lowercase(),
        "done",
        "install task failed: {:?}",
        done.error
    );

    // Both legacy migration paths still demand platform authorization.
    // A superadmin can queue the task but cannot bypass package verification.
    let spec = "agistack-plugin-json-tools";
    let (_, _, installed) = post("/api/v1/plugins/inspect", Some(json!({"spec": spec}))).await;
    let digest = installed["package_sha256"].as_str().unwrap();
    for migration in ["session_document_migration", "ui_module_migration"] {
        for (uri, mut body) in [
            ("/api/v1/plugins/install", json!({"spec":spec})),
            (
                "/api/v1/plugins/agistack-plugin-json-tools/update",
                json!({}),
            ),
        ] {
            body[migration] = json!("0".repeat(64));
            body["expected_sha256"] = json!(digest);
            for key in [&owner_key.plaintext_once, &admin_key.plaintext_once] {
                let (status, _, _) =
                    send_req("POST", uri, None, Some(key.clone()), Some(body.clone())).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
            }
            let (status, _, queued) = post(uri, Some(body)).await;
            assert_eq!(status, StatusCode::OK);
            let task = pm
                .tasks()
                .wait_for(queued["id"].as_str().unwrap(), 10_000)
                .await
                .unwrap();
            assert_eq!(task.status, agistack_plugins::PluginTaskStatus::Failed);
        }
    }

    // 4. Authenticated Cloud viewer can still read UI assembly and sandboxed static UI assets.
    let (status, _, _) = send_req(
        "GET",
        "/api/v1/ui/assembly",
        None,
        Some(viewer_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, headers, _) = send_req(
        "GET",
        "/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html",
        None,
        Some(viewer_key.plaintext_once.clone()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.contains_key("content-security-policy"));

    // Superadmin can toggle the plugin.
    let (status, _, _) = send_req(
        "POST",
        "/api/v1/plugins/agistack-plugin-json-tools/toggle",
        None,
        Some(sa_api_key.clone()),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 5. Desktop local_ipc regression test: IPC secret authenticates as platform superadmin.
    let desktop_dir =
        std::env::temp_dir().join(format!("agistack-desktop-ipc-{}", uuid::Uuid::new_v4()));
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &desktop_dir,
        desktop_kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let desktop_identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let desktop_state = ApiState::new("desktop", desktop_kernel, desktop_pm, desktop_identity)
        .with_ipc_secret("desktop-ipc-secret-123");
    let desktop_app = build_router(desktop_state, None);
    let resp = desktop_app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/tenants")
                .header("x-agistack-ipc-secret", "desktop-ipc-secret-123")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "id": "local-org", "name": "Local Org" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "desktop local_ipc principal must be recognized as platform superadmin"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&desktop_dir);
}
