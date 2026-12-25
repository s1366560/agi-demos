//! End-to-end HTTP integration test combining `agistack-api` with the real
//! QuickJS-NG WASM executor (`WasmtimePtcRuntime`) from `agistack-ptc-wasm`.
//!
//! Lives in `tests/snapshots` so `agistack-api` stays 100% decoupled from
//! `agistack-ptc-wasm` and `agistack-core` (including in `[dev-dependencies]`).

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

// In-process fixture for an authenticated Desktop transport. The
// unauthenticated development fallback cannot administer the marketplace.
const IPC_FIXTURE: &str = "in-process-wasm-roundtrip";

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, val) = send_with_headers(app, method, uri, body).await;
    (status, val)
}

async fn send_with_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-agistack-ipc-secret", IPC_FIXTURE);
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
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (parts.status, parts.headers, val)
}

async fn patch_snapshot(app: &axum::Router, uri: &str) -> (u64, Value) {
    const HEADER: &str = "x-agistack-patch-revision";
    let (status, headers, body) = send_with_headers(app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .split(',')
        .any(|name| name.trim().eq_ignore_ascii_case(HEADER)));
    (headers[HEADER].to_str().unwrap().parse().unwrap(), body)
}

async fn open_desktop(root: &std::path::Path) -> (Arc<PluginManager>, axum::Router) {
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.replace_indexes(vec![]).unwrap();
    pm.bootstrap_installed_plugins().await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state =
        ApiState::new("desktop", kernel, Arc::clone(&pm), identity).with_ipc_secret(IPC_FIXTURE);
    (pm, build_router(state, None))
}

async fn install_json_tools(pm: &PluginManager, app: &axum::Router) {
    let (status, task) = send_json(
        app,
        "POST",
        "/api/v1/plugins/install",
        Some(json!({ "spec": "agistack-plugin-json-tools" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let final_snap = pm
        .tasks()
        .wait_for(task["id"].as_str().unwrap(), 90_000)
        .await
        .unwrap();
    assert_eq!(
        final_snap.status,
        agistack_plugins::PluginTaskStatus::Done,
        "install failed: {:?}",
        final_snap.error
    );
}

#[tokio::test]
async fn zero_privilege_wasm_plugin_full_http_route_ui_asset_and_lifecycle_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    // 1. Search official catalog for json-tools.
    let (status, search) =
        send_json(&app, "GET", "/api/v1/plugins/market/search?q=json", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(search["total"].as_u64().unwrap_or(0) >= 1);

    // 2. Install agistack-plugin-json-tools (Schema v2: WASM tools + HTTP routes + UI iframe + settings).
    install_json_tools(&pm, &app).await;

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
                .header("x-agistack-ipc-secret", IPC_FIXTURE)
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
        .wait_for(uninst["id"].as_str().unwrap(), 60_000)
        .await
        .unwrap();
    assert_eq!(format!("{:?}", uninst_done.status).to_lowercase(), "done");
}

#[tokio::test]
async fn snapshot_plugin_config_conflict_and_disabled_restart_restore_the_committed_value() {
    const CONFIG: &str = "/api/v1/plugins/agistack-plugin-json-tools/config";
    const VERSIONED: &str = "/api/v1/plugins/agistack-plugin-json-tools/config?versioned=true";
    const TOGGLE: &str = "/api/v1/plugins/agistack-plugin-json-tools/toggle";
    const FORMAT: &str = "/api/v1/p/agistack-plugin-json-tools/format";

    let tmp = tempfile::tempdir().unwrap();
    let saved = {
        let (pm, app) = open_desktop(tmp.path()).await;
        install_json_tools(&pm, &app).await;
        let (status, before) = send_json(&app, "GET", VERSIONED, None).await;
        assert_eq!(status, StatusCode::OK);
        let save = |indent| {
            let mut config = before["config"].clone();
            config["indent"] = json!(indent);
            let body = json!({"config":config, "expected_revision":before["revision"]});
            send_json(&app, "PUT", CONFIG, Some(body))
        };
        let (status, saved) = save(4).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["revision"], before["revision"].as_u64().unwrap() + 1);
        let (conflict, failure) = save(8).await;
        assert_eq!(conflict, StatusCode::CONFLICT);
        assert_eq!(failure["error"], "CONFIG_CONFLICT");
        assert_eq!(failure["failure"]["domain"], "configuration");
        assert_eq!(
            send_json(&app, "GET", VERSIONED, None).await,
            (StatusCode::OK, saved.clone())
        );
        let (status, _) = send_json(&app, "POST", TOGGLE, Some(json!({"enabled":false}))).await;
        assert_eq!(status, StatusCode::OK);
        pm.kernel().dispose().await;
        saved
    };

    // Rebuild the manager, event bus, and router from the same profile directory.
    let (pm, app) = open_desktop(tmp.path()).await;
    let (status, disabled) = send_json(&app, "POST", FORMAT, Some(json!({}))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(disabled["error"], "plugin_disabled");
    let (status, inactive) = send_json(&app, "GET", VERSIONED, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(inactive["applied"], false);
    assert_eq!(inactive["revision"], saved["revision"]);
    assert_eq!(inactive["config"], saved["config"]);

    let (status, _) = send_json(&app, "POST", TOGGLE, Some(json!({"enabled":true}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        send_json(&app, "GET", VERSIONED, None).await,
        (StatusCode::OK, saved)
    );
    let (status, reply) = send_json(&app, "POST", FORMAT, Some(json!({"data":{"item":1}}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["indent"], 4);
    assert_eq!(reply["formatted"], "{\n    \"item\": 1\n}");
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn snapshot_profile_patch_revision_serializes_config_toggle_and_permissions() {
    const OVERVIEW: &str = "/api/v1/plugins";
    const CONFIG: &str = "/api/v1/plugins/agistack-plugin-json-tools/config";
    const VERSIONED: &str = "/api/v1/plugins/agistack-plugin-json-tools/config?versioned=true";
    const TOGGLE: &str = "/api/v1/plugins/agistack-plugin-json-tools/toggle";
    const PERMISSIONS: &str = "/api/v1/plugins/agistack-plugin-json-tools/permissions";
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    install_json_tools(&pm, &app).await;

    let (initial, overview) = patch_snapshot(&app, OVERVIEW).await;
    let grants = &overview["plugins"][0]["permissions_granted"];
    assert!(!grants.as_array().unwrap().is_empty());
    let (revision, row) = patch_snapshot(&app, VERSIONED).await;
    assert_eq!(initial, revision);
    assert_eq!(
        patch_snapshot(&app, CONFIG).await,
        (initial, row["config"].clone())
    );

    // A lifecycle write invalidates the profile snapshot without changing the row's config revision.
    let disable = json!({"enabled":false, "expected_patch_revision":initial});
    let (status, _) = send_json(&app, "POST", TOGGLE, Some(disable)).await;
    assert_eq!(status, StatusCode::OK);
    for (method, uri, mut body) in [
        ("POST", TOGGLE, json!({"enabled":true})),
        ("PUT", PERMISSIONS, json!({"granted_permissions":[]})),
        (
            "PUT",
            CONFIG,
            json!({"expected_revision":row["revision"],"config":{"indent":8}}),
        ),
    ] {
        body["expected_patch_revision"] = json!(initial);
        let (status, problem) = send_json(&app, method, uri, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{uri}");
        assert_eq!(problem["error"], "plugin_manager/revision_conflict");
        assert_eq!(problem["failure"]["code"], "PATCH_REVISION_CONFLICT");
    }
    let (latest, inactive) = patch_snapshot(&app, VERSIONED).await;
    assert_eq!(latest, initial + 1);
    assert_eq!(inactive["revision"], row["revision"]);
    assert_eq!(inactive["config"], row["config"]);
    assert_eq!(inactive["applied"], false);

    let allow = json!({"granted_permissions":grants,"expected_patch_revision":latest});
    let (status, _) = send_json(&app, "PUT", PERMISSIONS, Some(allow)).await;
    assert_eq!(status, StatusCode::OK);
    let (fresh, _) = patch_snapshot(&app, OVERVIEW).await;
    assert_eq!(fresh, latest + 1);
    let edit = json!({"config":{"indent":6},"expected_revision":row["revision"],"expected_patch_revision":fresh});
    let (status, saved) = send_json(&app, "PUT", CONFIG, Some(edit)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["revision"], row["revision"].as_u64().unwrap() + 1);
    // A legacy client can still re-enable the plugin without a profile precondition.
    let (status, _) = send_json(&app, "POST", TOGGLE, Some(json!({"enabled":true}))).await;
    assert_eq!(status, StatusCode::OK);
    let (final_revision, active) = patch_snapshot(&app, VERSIONED).await;
    assert_eq!(final_revision, fresh + 2);
    assert_eq!(active["applied"], true);
    assert_eq!(active["config"]["indent"], 6);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn batch_toggle_checks_profile_revision_and_commits_once() {
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    install_json_tools(&pm, &app).await;
    let (initial, _) = patch_snapshot(&app, "/api/v1/plugins").await;
    let id = "agistack-plugin-json-tools";
    let payload =
        json!({"expected_patch_revision":initial,"changes":[{"row_id":id,"enabled":false}]});
    let uri = "/api/v1/plugins/batch/toggle";
    let (status, response) = send_json(&app, "POST", uri, Some(payload.clone())).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["revision"], initial + 1);
    assert!(!pm.runtime().plugin_registry().is_active(id));
    let (status, _) = send_json(&app, "POST", uri, Some(payload)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(pm.patch_revision().unwrap(), initial + 1);
    pm.kernel().dispose().await;
}

const ROWS: &str = "/api/v1/plugins/rows";
const ROW: &str = "/api/v1/plugins/rows/demo.extra";

struct RowPlugin;

impl agistack_runtime::PluginFactory for RowPlugin {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        agistack_runtime::ZeroPrivilegePlugin::manifest(self)
    }

    fn build(&self) -> Arc<dyn agistack_runtime::ZeroPrivilegePlugin> {
        Arc::new(Self)
    }
}

#[async_trait::async_trait]
impl agistack_runtime::ZeroPrivilegePlugin for RowPlugin {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        let mut manifest = agistack_runtime::PluginManifestV2::new(
            "demo.base",
            "Row test",
            "1.0.0",
            agistack_runtime::PluginRuntimeKind::NativeModule,
        );
        manifest.schema_version = "2.1".into();
        manifest.multi_instance = true;
        manifest.settings.defaults = json!({"label": "default"});
        manifest
    }

    async fn activate(
        &self,
        _: &agistack_runtime::ScopedHostApi,
    ) -> agistack_runtime::RuntimeResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn native_row_create_and_remove_require_matching_profile_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    pm.register_native_plugin(Arc::new(RowPlugin));
    pm.bootstrap_all(&[]).await;
    let (initial, _) = patch_snapshot(&app, "/api/v1/plugins").await;
    let mut body = json!({"plugin_id":"demo.base", "row_id":"demo.extra"});
    let (status, _) = send_json(&app, "POST", ROWS, Some(body.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = send_json(&app, "DELETE", ROW, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(pm.patch_revision().unwrap(), initial);

    body["expected_patch_revision"] = json!(initial);
    let mut elevated = body.clone();
    elevated["granted_permissions"] = json!(["*"]);
    let (status, _) = send_json(&app, "POST", ROWS, Some(elevated)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, headers, response) =
        send_with_headers(&app, "POST", ROWS, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let created = initial + 1;
    assert_eq!(response, json!({"revision":created}));
    assert_eq!(headers["x-agistack-patch-revision"], created.to_string());
    assert!(pm.runtime().plugin_registry().is_active("demo.base"));
    assert!(!pm.runtime().plugin_registry().is_active("demo.extra"));

    let (status, problem) = send_json(&app, "POST", ROWS, Some(body.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["error"], "plugin_manager/revision_conflict");
    body["expected_patch_revision"] = json!(created);
    let (status, problem) = send_json(&app, "POST", ROWS, Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["error"], "plugin_manager/row_conflict");

    // Configure the disabled row, then activate it without changing its source.
    let config = json!({"config":{"label":"only-here"}, "expected_patch_revision":created});
    let (status, _) = send_json(
        &app,
        "PUT",
        "/api/v1/plugins/demo.extra/config",
        Some(config),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let enable = json!({"enabled":true,"expected_patch_revision":created+1});
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/v1/plugins/demo.extra/toggle",
        Some(enable),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (active_revision, value) = patch_snapshot(&app, "/api/v1/plugins/demo.extra/config").await;
    assert_eq!(active_revision, created + 2);
    assert_eq!(value["label"], "only-here");
    let (_, base) = patch_snapshot(&app, "/api/v1/plugins/demo.base/config").await;
    assert_eq!(base["label"], "default");
    let stale = format!("{ROW}?expected_patch_revision={created}");
    let (status, problem) = send_json(&app, "DELETE", &stale, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(problem["failure"]["code"], "PATCH_REVISION_CONFLICT");
    assert!(pm.runtime().plugin_registry().is_active("demo.extra"));
    let current = format!("{ROW}?expected_patch_revision={active_revision}");
    let (status, headers, response) = send_with_headers(&app, "DELETE", &current, None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response, json!({"revision":active_revision+1}));
    assert_eq!(
        headers["x-agistack-patch-revision"],
        (active_revision + 1).to_string()
    );
    assert!(pm.runtime().plugin_registry().is_active("demo.base"));
    assert!(!pm.runtime().plugin_registry().is_active("demo.extra"));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn native_row_writes_reject_tenant_owners_without_platform_privileges() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        tmp.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let (owner, _) = identity
        .create_user(
            "owner@example.test",
            "Owner",
            &agistack_vault_auth::generate_urlsafe_token(32),
            "default",
            agistack_vault_auth::TenantRole::Owner,
        )
        .unwrap();
    let (_, key) = identity
        .mint_tenant_api_key(
            "default",
            &owner.id,
            "row-test",
            agistack_vault_auth::TenantRole::Owner,
        )
        .unwrap();
    let state = ApiState::new("cloud", kernel, pm.clone(), identity).with_require_auth(true);
    let app = build_router(state, None);
    for (method, uri, body) in [
        (
            "POST",
            "/api/v1/plugins/batch/patch",
            json!({"changes":[{"row_id":"demo.base","enabled":false,"granted_permissions":[]}],"expected_patch_revision":0}),
        ),
        (
            "POST",
            ROWS,
            json!({"plugin_id":"demo.base","row_id":"demo.extra","expected_patch_revision":0}),
        ),
        (
            "DELETE",
            "/api/v1/plugins/rows/demo.extra?expected_patch_revision=0",
            Value::Null,
        ),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("x-api-key", &key.plaintext_once)
            .body(Body::from(body.to_string()))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(pm.patch_revision().unwrap(), 0);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn mixed_profile_patch_is_one_version_and_conflicts_preserve_all_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    pm.register_native_plugin(Arc::new(RowPlugin));
    pm.bootstrap_all(&[]).await;
    let uri = "/api/v1/plugins/batch/patch";
    let body = json!({"expected_patch_revision":0,"changes":[
        {"row_id":"demo.base","enabled":false},
        {"op":"insert","plugin_id":"demo.base","row_id":"demo.extra","enabled":true,
         "config":{"label":"new"},"granted_permissions":[]}
    ]});
    let (status, headers, output) = send_with_headers(&app, "POST", uri, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{output}");
    assert_eq!(headers["x-agistack-patch-revision"], "1");
    assert_eq!(output, json!({"revision":1}));
    assert_eq!(
        send_json(&app, "POST", uri, Some(body)).await.0,
        StatusCode::CONFLICT
    );
    let conflict = json!({"expected_patch_revision":1,"changes":[
        {"row_id":"demo.base","enabled":true},
        {"row_id":"demo.extra","config":{"label":"wrong"},"expected_revision":0}
    ]});
    let (status, error) = send_json(&app, "POST", uri, Some(conflict)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"], "CONFIG_CONFLICT");
    assert!(!pm.runtime().plugin_registry().is_active("demo.base"));
    assert!(pm.runtime().plugin_registry().is_active("demo.extra"));
    let (revision, config) = patch_snapshot(&app, "/api/v1/plugins/demo.extra/config").await;
    assert_eq!(revision, 1);
    assert_eq!(config["label"], "new");
    let remove = json!({"expected_patch_revision":1,"changes":[
        {"row_id":"demo.extra","op":"remove"},
        {"row_id":"demo.base","enabled":true}
    ]});
    let (status, output) = send_json(&app, "POST", uri, Some(remove)).await;
    assert_eq!(status, StatusCode::OK, "{output}");
    assert_eq!(output["revision"], 2);
    assert!(pm.runtime().plugin_registry().is_active("demo.base"));
    assert!(pm.get_plugin_config("demo.extra").await.is_err());
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn disk_rows_reuse_only_the_package_and_survive_restart_and_safe_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("profiles/desktop/installed/demo.echo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("agistack-plugin.json"),
        json!({
            "id":"demo.echo","schema_version":"2.1","version":"1.0.0","name":"Disk",
            "multi_instance":true,"runtime":{"kind":"wasm_js","entry":"echo.js"},
            "routes":[{"method":"GET","path":"/echo"}],
            "permissions":{"required":["route:register:/echo"]},
            "settings":{"defaults":{"label":"base"}}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("echo.js"),
        "async function handleRoute(req,config){ return {status:200,body:{label:config.label}}; }",
    )
    .unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    let echo = "/api/v1/p/demo.extra/echo";
    assert_eq!(
        send_json(&app, "GET", "/api/v1/p/demo.echo/echo", None)
            .await
            .1["label"],
        "base"
    );
    pm.insert_plugin_row_at_revision("demo.echo", "demo.extra", 0)
        .await
        .unwrap();
    pm.update_plugin_config("demo.extra", json!({"label":"second"}))
        .await
        .unwrap();
    pm.toggle_plugin("demo.extra", true, false).await.unwrap();
    assert_eq!(
        send_json(&app, "GET", echo, None).await.1["label"],
        "second"
    );
    assert_eq!(
        send_json(&app, "GET", "/api/v1/p/demo.echo/echo", None)
            .await
            .1["label"],
        "base"
    );
    let (_, overview) = patch_snapshot(&app, "/api/v1/plugins").await;
    let rows = overview["plugins"].as_array().unwrap();
    let extra = rows.iter().find(|r| r["id"] == "demo.extra").unwrap();
    assert_eq!(extra["plugin_id"], "demo.echo");
    assert_eq!(extra["multi_instance"], true);
    assert_eq!(extra["can_uninstall"], false);
    assert!(pm.inspect_spec("demo.extra").await.is_ok());
    assert!(pm.enqueue_uninstall("demo.echo").is_err());
    pm.kernel().dispose().await;
    let safe = PluginManager::new(
        "desktop",
        tmp.path(),
        HostKernel::new("desktop"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    safe.bootstrap_with_options(
        &[],
        agistack_plugins::PluginBootstrapOptions {
            disable_external_plugins: true,
        },
    )
    .await;
    assert_eq!(safe.patch_revision().unwrap(), 3);
    assert!(!safe.runtime().plugin_registry().is_active("demo.extra"));
    assert!(!safe.runtime().plugin_registry().is_active("demo.echo"));
    safe.kernel().dispose().await;
    let (pm, app) = open_desktop(tmp.path()).await;
    assert_eq!(
        send_json(&app, "GET", echo, None).await.1["label"],
        "second"
    );
    pm.remove_plugin_row_at_revision("demo.extra", 3)
        .await
        .unwrap();
    assert!(pm.runtime().plugin_registry().is_active("demo.echo"));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn plugin_install_http_binds_approval_to_inspected_package_and_publisher() {
    use agistack_plugins::{agipkg, PluginTaskStatus};
    use agistack_runtime::{PluginManifestV2, PluginRuntimeKind};
    let tmp = tempfile::tempdir().unwrap();
    let (pm, app) = open_desktop(tmp.path()).await;
    let stage = tmp.path().join("stage");
    let key = tmp.path().join("publisher.key");
    let package = tmp.path().join("acme.review.agipkg");
    std::fs::create_dir(&stage).unwrap();
    let publisher = agipkg::keygen(&key).unwrap();
    let publish = |name: &str| {
        let mut manifest =
            PluginManifestV2::new("acme.review", name, "1.0.0", PluginRuntimeKind::Declarative);
        manifest.schema_version = "2.1".into();
        std::fs::write(
            stage.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        agipkg::pack(&stage, &package).unwrap();
        assert_eq!(agipkg::sign(&package, &key).unwrap(), publisher);
    };
    publish("Approved");
    for replaced in [true, false] {
        let (status, preview) = send_json(
            &app,
            "POST",
            "/api/v1/plugins/inspect",
            Some(json!({"spec":package})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["signer_key_id"], publisher);
        assert_eq!(preview["trusted"], false);
        assert_eq!(preview["requires_publisher_trust"], true);
        let digest = preview["package_sha256"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        if replaced {
            std::fs::remove_file(&package).unwrap();
            publish("Replacement");
        }
        let (status, task) = send_json(
            &app,
            "POST",
            "/api/v1/plugins/install",
            Some(json!({"spec":package,"expected_sha256":digest,"accept_risk":true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{task}");
        let result = pm
            .tasks()
            .wait_for(task["id"].as_str().unwrap(), 30_000)
            .await
            .unwrap();
        if replaced {
            assert_eq!(result.status, PluginTaskStatus::Failed);
            assert!(result.error.unwrap().contains("changed since inspection"));
            assert!(!pm.runtime().plugin_registry().is_active("acme.review"));
        } else {
            assert_eq!(result.status, PluginTaskStatus::Done, "{:?}", result.error);
            assert!(pm.runtime().plugin_registry().is_active("acme.review"));
        }
    }
    pm.kernel().dispose().await;
}
