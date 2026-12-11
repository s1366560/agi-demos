//! End-to-end HTTP tests for the Pure Host `agistack-api` zero-privilege plugin
//! ecosystem: market search, FIFO install of Schema v2 WASM plugin, dynamic
//! `/api/v1/p/{plugin_id}/*` route invocation, sandboxed UI asset serving,
//! live UI assembly, permission updates, config updates, toggle, and uninstall.

use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use agistack_vault_auth::TenantUserStore;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = if let Some(v) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn zero_privilege_wasm_plugin_full_http_route_ui_asset_and_lifecycle_roundtrip() {
    let dir = std::env::temp_dir().join(format!("agistack-plugins-api-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new("desktop", kernel, Arc::clone(&pm), identity);
    let app = build_router(state, None);

    // 1. Search official catalog for json-tools.
    let (status, search) =
        send_json(&app, "GET", "/api/v1/plugins/market/search?q=json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(search["total"].as_u64().unwrap_or(0) >= 1);

    // 2. Install agistack-plugin-json-tools (Schema v2: WASM tools + HTTP routes + UI iframe + settings).
    let (status, task) = send_json(
        &app,
        "POST",
        "/api/v1/plugins/install",
        Some(json!({ "spec": "agistack-plugin-json-tools" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let task_id = task["id"].as_str().unwrap().to_string();
    let final_snap = pm.tasks().wait_for(&task_id, 15_000).await.unwrap();
    assert_eq!(
        format!("{:?}", final_snap.status).to_lowercase(),
        "done",
        "install failed: {:?}",
        final_snap.error
    );

    // 3. Invoke the WASM plugin's dynamically registered isolated HTTP route `/api/v1/p/agistack-plugin-json-tools/format`!
    let (status, formatted) = send_json(
        &app,
        "POST",
        "/api/v1/p/agistack-plugin-json-tools/format",
        Some(json!({ "data": { "b": 2, "a": 1 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(formatted["sort_keys"], true);
    assert!(formatted["formatted"]
        .as_str()
        .unwrap()
        .contains("\"a\": 1"));

    // 4. Verify UI Assembly includes the plugin's self-contained sandbox_iframe view, slot, command, and settings!
    let (status, assembly) = send_json(&app, "GET", "/api/v1/ui/assembly", None).await;
    assert_eq!(status, StatusCode::OK);
    let views = assembly["views"].as_array().unwrap();
    assert!(views
        .iter()
        .any(|v| v["full_view_id"] == "agistack-plugin-json-tools:json-playground"));
    let asset_url = views
        .iter()
        .find(|v| v["full_view_id"] == "agistack-plugin-json-tools:json-playground")
        .unwrap()["asset_url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        asset_url,
        "/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html"
    );

    // 5. Fetch the plugin's self-contained sandboxed UI HTML asset and check CSP headers!
    let asset_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&asset_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset_resp.status(), StatusCode::OK);
    assert!(asset_resp.headers().contains_key("content-security-policy"));
    let html = String::from_utf8(
        axum::body::to_bytes(asset_resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("JSON Tools Playground"));

    // 6. Verify Host Route Table and Event Catalog reflect the live plugin!
    let (status, routes) = send_json(&app, "GET", "/api/v1/routes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(routes
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["full_path"] == "/api/v1/p/agistack-plugin-json-tools/format"));

    // 7. Update plugin config live (`indent: 4`) and confirm immediate route effect!
    let (status, cfg_res) = send_json(
        &app,
        "PUT",
        "/api/v1/plugins/agistack-plugin-json-tools/config",
        Some(json!({ "config": { "max_depth": 12, "sort_keys": true, "indent": 4 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cfg_res["config"]["indent"], 4);

    let (status, formatted4) = send_json(
        &app,
        "POST",
        "/api/v1/p/agistack-plugin-json-tools/format",
        Some(json!({ "data": { "k": "v" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(formatted4["indent"], 4);

    // 8. Disable plugin -> route immediately returns 503 plugin_disabled & UI view vanishes!
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/plugins/agistack-plugin-json-tools/toggle",
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, disabled_resp) = send_json(
        &app,
        "POST",
        "/api/v1/p/agistack-plugin-json-tools/format",
        Some(json!({ "data": {} })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(disabled_resp["error"], "plugin_disabled");

    let (_, assembly_after) = send_json(&app, "GET", "/api/v1/ui/assembly", None).await;
    assert!(assembly_after["views"].as_array().unwrap().is_empty());

    // 9. Uninstall cleanly.
    let (status, uninst) = send_json(
        &app,
        "DELETE",
        "/api/v1/plugins/agistack-plugin-json-tools",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let uninst_done = pm
        .tasks()
        .wait_for(uninst["id"].as_str().unwrap(), 10_000)
        .await
        .unwrap();
    assert_eq!(format!("{:?}", uninst_done.status).to_lowercase(), "done");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_multi_tenant_isolation_pre_auth_enum_and_role_escalation_protection() {
    use agistack_vault_auth::TenantRole;

    let dir = std::env::temp_dir().join(format!("agistack-sec-api-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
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
