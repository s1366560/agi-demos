//! Signed packages are exercised through the real router and profile store.
use super::*;
use agistack_plugins::agipkg::{keygen, pack, sign};
use agistack_plugins::{PluginInstallRequest, PluginTaskStatus};
use std::{fs, path::Path};

const PANEL: &str = "ext.pinned";
const BASE: &str = "/api/v1/ui/leases";

async fn publish(
    state: &ApiState,
    root: &Path,
    id: &str,
    label: &str,
    imports: &[&str],
    parallel: bool,
) {
    let dir = stage_package(root, id, label, imports, parallel);
    let package = root.join(format!("{id}.agipkg"));
    let result = submit(state, &dir, &package, &root.join("ui.key")).await;
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
}

fn stage_package(
    root: &Path,
    id: &str,
    label: &str,
    imports: &[&str],
    parallel: bool,
) -> std::path::PathBuf {
    let key = root.join("ui.key");
    if !key.exists() {
        keygen(&key).unwrap();
        let public = fs::read_to_string(key.with_extension("pub")).unwrap();
        fs::write(
            root.join("profiles/cloud/trusted_publishers.json"),
            json!([public.trim()]).to_string(),
        )
        .unwrap();
    }
    let dir = root.join(format!("stage-{id}"));
    fs::create_dir_all(dir.join("ui")).unwrap();
    fs::write(
        dir.join("ui/main.mjs"),
        "export const load = () => import('./part.mjs');",
    )
    .unwrap();
    fs::write(
        dir.join("ui/part.mjs"),
        format!("export const title = '{label}'"),
    )
    .unwrap();
    fs::write(dir.join("ui/panel.css"), format!(".title{{color:{label}}}")).unwrap();
    let spec = json!({
        "schema_version":"2.1", "id":id, "name":"Panel", "version":"1.0.0",
        "runtime":{"kind":"declarative", "parallel":parallel},
        "settings":{"schema":{"type":"object"},"secret_fields":["token","nested.private"]},
        "permissions":{"required":["ui:client_module","ui:slot:header.actions"]},
        "ui":{"external_imports":imports, "slots":[{"slot":"header.actions","id":"panel",
            "title":label, "renderer":"client_module","scope":"session_maybe",
            "entry":"ui/main.mjs","export_name":"Panel","match_key":"test"}]},
        "assets":{"ui_dir":"ui"}
    });
    fs::write(dir.join("agistack-plugin.json"), spec.to_string()).unwrap();
    dir
}

async fn submit(
    state: &ApiState,
    dir: &Path,
    package: &Path,
    key: &Path,
) -> agistack_plugins::PluginTaskSnapshot {
    pack(dir, package).unwrap();
    sign(package, key).unwrap();
    let pm = &state.plugin_manager;
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: package.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    pm.tasks().wait_for(&task.id, 10000).await.unwrap()
}

async fn manage(app: &Router, jwt: &str, method: &str, path: &str, payload: Value) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("{BASE}{path}"))
                .header(header::AUTHORIZATION, jwt)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

fn cookie(response: &Response) -> String {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn open_request(app: &Router, jwt: &str, scope: &str) -> Value {
    let assembly = parse(fetch(app, "/api/v1/ui/assembly", jwt).await).await;
    assert!(assembly["parallel_plugins"]
        .as_array()
        .unwrap()
        .contains(&json!(PANEL)));
    let slot = assembly["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["plugin_id"] == PANEL)
        .unwrap();
    json!({"plugin_id":PANEL,"entry":slot["module_url"],"scope":scope})
}

async fn open(app: &Router, jwt: &str, scope: &str) -> (Value, String) {
    let request = open_request(app, jwt, scope).await;
    let response = manage(app, jwt, "POST", "", request).await;
    assert_eq!(response.status(), 200);
    let ticket = cookie(&response);
    (parse(response).await, ticket)
}

async fn content(app: &Router, url: &str, cookie: &str) -> String {
    let response = fetch(app, url, cookie).await;
    assert_eq!(response.status(), 200, "{url}");
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn leased_modules_survive_same_version_replacement_ticket_rotation_and_restart() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, PANEL, "red", &[], true).await;
    let (old, first_ticket) = open(&app, &jwt, "tab-a").await;
    let old_url = old["entry"].as_str().unwrap();
    let key = old["lease_id"].as_str().unwrap();
    let principal = state
        .resolve_principal(Some(&jwt), None, None, BASE)
        .unwrap();
    let stale = |id: &str, row: &Value| {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, jwt.parse().unwrap());
        headers.insert(
            "x-agistack-plugin-generation",
            row["generation"].as_str().unwrap().parse().unwrap(),
        );
        headers.insert(
            "x-agistack-ui-lease",
            row["lease_id"].as_str().unwrap().parse().unwrap(),
        );
        crate::dynamic_router::stale_activation(
            &state,
            id,
            &principal,
            &headers,
            &Default::default(),
        )
    };
    assert!(!stale(PANEL, &old));
    assert!(stale("ext.foreign", &old));
    assert_eq!(old["assembly"]["slots"][0]["title"], "red");
    assert_eq!(old["assembly"]["slots"][0]["module_url"], old_url);
    let chunk = old_url.replace("main.mjs", "part.mjs");
    assert!(content(&app, &chunk, &first_ticket).await.contains("red"));
    publish(&state, &dir, PANEL, "blue", &[], true).await;
    let (resumed, ticket_a) = open(&app, &jwt, "tab-a").await;
    assert_eq!(resumed["lease_id"], key);
    assert_eq!(resumed["entry"], old_url);
    let (new, ticket_b) = open(&app, &jwt, "tab-b").await;
    assert!(stale(PANEL, &old));
    assert!(!stale(PANEL, &new));
    let current = new["entry"].as_str().unwrap();
    assert_ne!(new["generation"], old["generation"]);
    for panel in [&old, &new, &resumed] {
        assert_eq!(panel["graph"]["plugins"][0]["version"], "1.0.0");
    }
    assert_ne!(
        new["graph"]["plugins"][0]["rev"],
        old["graph"]["plugins"][0]["rev"]
    );
    let both = format!("{ticket_a}; {ticket_b}");
    assert!(content(&app, &chunk, &both).await.contains("red"));
    assert!(
        content(&app, &current.replace("main.mjs", "panel.css"), &both)
            .await
            .contains("blue")
    );
    assert_eq!(fetch(&app, &chunk, &ticket_b).await.status(), 401);
    let combo = format!(
        "/api/v1/plugins/leases/{key}/combo.mjs?entries={PANEL}@{}",
        old["graph"]["plugins"][0]["rev"].as_str().unwrap()
    );
    assert!(content(&app, &combo, &both).await.contains(old_url));
    let renew = format!("/{key}/renew");
    let rotated = manage(&app, &jwt, "POST", &renew, json!({})).await;
    assert_eq!(rotated.status(), 200);
    assert!(content(&app, &chunk, &cookie(&rotated))
        .await
        .contains("red"));
    assert_eq!(fetch(&app, current, &ticket_b).await.status(), 200);
    state.kernel.dispose().await;

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    pm.bootstrap_all(&[]).await;
    let restarted = ApiState::new("cloud", kernel, pm, state.identity.clone())
        .with_require_auth(true)
        .with_jwt_secret(state.jwt_secret.clone());
    let app = build_router(restarted.clone(), None);
    assert_eq!(fetch(&app, &chunk, &ticket_a).await.status(), 401);
    let renewed = manage(&app, &jwt, "POST", &renew, json!({})).await;
    assert_eq!(renewed.status(), 200);
    let after = cookie(&renewed);
    let restored = parse(renewed).await;
    assert_eq!(restored["lease_id"], key);
    assert_ne!(restored["generation"], old["generation"]);
    assert!(content(&app, &chunk, &after).await.contains("red"));
    let renewed_again = manage(&app, &jwt, "POST", &renew, json!({})).await;
    let other = manage(
        &app,
        &jwt,
        "POST",
        &format!("/{}/renew", new["lease_id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    let closed = manage(&app, &jwt, "DELETE", &format!("/{key}"), json!({})).await;
    assert_eq!(closed.status(), 204);
    let expired = closed.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(expired.starts_with(&format!("agistack_modules_{key}=; Max-Age=0;")));
    assert!(expired.contains("Path=/api/v1/plugins/; HttpOnly; SameSite=Strict"));
    assert_eq!(fetch(&app, &chunk, &after).await.status(), 401);
    assert_eq!(
        fetch(&app, &chunk, &cookie(&renewed_again)).await.status(),
        401
    );
    assert_eq!(fetch(&app, &chunk, &jwt).await.status(), 404);
    assert_eq!(fetch(&app, current, &cookie(&other)).await.status(), 200);
    assert_eq!(
        manage(&app, &jwt, "POST", &renew, json!({})).await.status(),
        404
    );
    assert!(
        content(&app, &current.replace("main.mjs", "part.mjs"), &jwt)
            .await
            .contains("blue")
    );
    restarted.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn broken_signed_replacements_leave_the_live_entry_and_delayed_import_untouched() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, PANEL, "red", &[], true).await;
    let (old, ticket) = open(&app, &jwt, "one").await;
    let chunk = old["entry"]
        .as_str()
        .unwrap()
        .replace("main.mjs", "part.mjs");
    let expected = state.plugin_manager.parallel_entry(PANEL).unwrap();
    let stage = dir.join(format!("stage-{PANEL}"));
    let part = stage.join("ui/part.mjs");
    fs::remove_file(&part).unwrap();
    for source in [
        None,
        Some("export const load = () => import('./gone.js')"),
        Some("export const = >"),
        Some("export { f } from './missing.mjs'"),
    ] {
        if let Some(source) = source {
            fs::write(&part, source).unwrap();
        }
        let result = submit(
            &state,
            &stage,
            &dir.join("invalid.agipkg"),
            &dir.join("ui.key"),
        )
        .await;
        assert_eq!(result.status, PluginTaskStatus::Failed, "{result:?}");
        assert_eq!(
            state.plugin_manager.parallel_entry(PANEL).unwrap(),
            expected
        );
        assert!(content(&app, &chunk, &ticket).await.contains("red"));
    }
    fs::write(&part, "export const label = 'blue';").unwrap();
    let spec_path = stage.join("agistack-plugin.json");
    let mut spec: Value = serde_json::from_slice(&fs::read(&spec_path).unwrap()).unwrap();
    publish(&state, &dir, "ext.sibling", "green", &[PANEL], true).await;
    for missing in ["ext.unavailable", "ext.sibling"] {
        spec["ui"]["external_imports"] = json!([missing]);
        fs::write(&spec_path, spec.to_string()).unwrap();
        let result = submit(
            &state,
            &stage,
            &dir.join("invalid.agipkg"),
            &dir.join("ui.key"),
        )
        .await;
        assert_eq!(result.status, PluginTaskStatus::Failed, "{result:?}");
        assert_eq!(
            state.plugin_manager.parallel_entry(PANEL).unwrap(),
            expected
        );
        assert!(content(&app, &chunk, &ticket).await.contains("red"));
    }
    spec["ui"]["external_imports"] = json!([]);
    fs::write(&spec_path, spec.to_string()).unwrap();
    fs::remove_file(stage.join("ui/main.mjs")).unwrap();
    assert!(pack(&stage, &dir.join("missing.agipkg"))
        .unwrap_err()
        .contains("ui/main.mjs"));
    assert_eq!(
        state.plugin_manager.parallel_entry(PANEL).unwrap(),
        expected
    );
    assert!(content(&app, &chunk, &ticket).await.contains("red"));
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn lease_requires_live_grants_and_logout_expires_both_ticket_types() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, "ext.lib", "green", &["react"], false).await;
    publish(&state, &dir, PANEL, "red", &["ext.lib"], true).await;
    let (row, ticket) = open(&app, &jwt, "pinned").await;
    let entry = row["entry"].as_str().unwrap();
    let dep = &row["graph"]["plugins"][0];
    assert_eq!(dep["plugin_id"], "ext.lib");
    assert_eq!(
        fetch(&app, dep["entries"][0].as_str().unwrap(), &ticket)
            .await
            .status(),
        200
    );
    let grants = state.kernel.permissions().plugin_grants("ext.lib");
    state.kernel.permissions().revoke_plugin_grants("ext.lib");
    assert_eq!(fetch(&app, entry, &ticket).await.status(), 404);
    state
        .kernel
        .permissions()
        .set_plugin_grants("ext.lib", grants);
    let graph = fetch(&app, "/api/v1/ui/boot-graph", &jwt).await;
    let regular = cookie(&graph);
    let graph = parse(graph).await;
    let regular_entry = graph["plugins"][0]["entries"][0].as_str().unwrap();
    assert_eq!(fetch(&app, regular_entry, &regular).await.status(), 200);
    let signed_out = manage(&app, &jwt, "POST", "/logout", json!({})).await;
    assert_eq!(signed_out.status(), 204);
    let cleared = signed_out.headers().get_all(header::SET_COOKIE);
    assert_eq!(cleared.iter().count(), 2);
    assert!(cleared
        .iter()
        .all(|v| v.to_str().unwrap().contains("Max-Age=0;")));
    assert_eq!(fetch(&app, entry, &ticket).await.status(), 401);
    assert_eq!(fetch(&app, regular_entry, &regular).await.status(), 401);
    assert_eq!(parse(fetch(&app, BASE, &jwt).await).await, json!([]));
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn bound_http_dispatch_rejects_cross_tenant_reentry() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    let spec =
        serde_json::from_value(json!({"method":"GET","path":"/probe","auth":"required"})).unwrap();
    state
        .kernel
        .routes()
        .register(
            PANEL,
            &spec,
            agistack_runtime::route_handler(|_| async {
                agistack_runtime::PluginHttpResponse::ok_json(&json!({}))
            }),
            state.kernel.context().effects(),
        )
        .unwrap();
    let path = format!("/api/v1/p/{PANEL}/probe");
    assert_eq!(fetch(&app, &path, &jwt).await.status(), 200);
    let binding = state
        .kernel
        .events()
        .bind_execution(
            &agistack_runtime::ScopePath::Global,
            &PrincipalContext::local_desktop(),
        )
        .unwrap();
    assert_eq!(binding.run(fetch(&app, &path, &jwt)).await.status(), 403);
    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn admin_reclaim_unblocks_parallel_upgrade_and_enforces_superadmin_rbac() {
    let (state, dir) = make_api_state("cloud", true);
    let member_jwt = session(&state);
    let tenant_id = state.identity.list_tenants().unwrap()[0].id.clone();
    let (sa_user, _) = state
        .identity
        .create_user(
            "reclaim-sa@test",
            "Reclaim SA",
            "Passw0rd!123",
            &tenant_id,
            agistack_vault_auth::TenantRole::Superadmin,
        )
        .unwrap();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let sa_claims = agistack_vault_auth::AuthClaims {
        user_id: sa_user.id.clone(),
        tenant_id,
        email: sa_user.email.clone(),
        role: agistack_vault_auth::TenantRole::Superadmin,
        session_id: format!("sa-reclaim-{}", uuid::Uuid::new_v4()),
        issued_at_secs: now_secs,
        expires_at_secs: now_secs + 3_600,
    };
    let sa_jwt = format!(
        "Bearer {}",
        agistack_vault_auth::sign_session_token(&sa_claims, &state.jwt_secret).unwrap()
    );

    let app = build_router(state.clone(), None);
    // Install 1.0.0 and acquire a lease.
    publish(&state, &dir, PANEL, "v1", &[], true).await;
    let (_lease, _ticket) = open(&app, &member_jwt, "tab-1").await;

    // Upgrade to v2 (same version label diff -> new sha256) moves v1 to previous; v3 is blocked!
    publish(&state, &dir, PANEL, "v2", &[], true).await;
    let v3_dir = stage_package(&dir, PANEL, "v3", &[], true);
    let v3_pkg = dir.join("v3.agipkg");
    let blocked = submit(&state, &v3_dir, &v3_pkg, &dir.join("ui.key")).await;
    assert_eq!(blocked.status, PluginTaskStatus::Failed);

    // Regular member is forbidden from reclaiming leases (403).
    let denied = manage(
        &app,
        &member_jwt,
        "POST",
        "/reclaim",
        json!({ "plugin_id": PANEL, "idle_ms": 0 }),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // Superadmin reclaims idle lease -> 200 with reclaimed_idle == 1, remaining == 0.
    let ok = manage(
        &app,
        &sa_jwt,
        "POST",
        "/reclaim",
        json!({ "plugin_id": PANEL, "idle_ms": 0 }),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let report = parse(ok).await;
    assert_eq!(report["reclaimed_idle"], 1);
    assert_eq!(report["remaining"], 0);

    // Now v3 upgrade succeeds cleanly.
    let unblocked = submit(&state, &v3_dir, &v3_pkg, &dir.join("ui.key")).await;
    assert_eq!(unblocked.status, PluginTaskStatus::Done, "{unblocked:?}");

    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn renew_batch_renews_valid_and_reports_missing_leases_with_cookies() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    publish(&state, &dir, PANEL, "v1", &[], true).await;
    let (lease_a, _) = open(&app, &jwt, "tab-a").await;
    let (lease_b, _) = open(&app, &jwt, "tab-b").await;
    let id_a = lease_a["lease_id"].as_str().unwrap().to_string();
    let id_b = lease_b["lease_id"].as_str().unwrap().to_string();

    let empty = manage(
        &app,
        &jwt,
        "POST",
        "/renew-batch",
        json!({ "lease_ids": [] }),
    )
    .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);

    let resp = manage(
        &app,
        &jwt,
        "POST",
        "/renew-batch",
        json!({ "lease_ids": [id_a, id_b, id_a, "missing-lease"] }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let set_cookies: Vec<_> = resp.headers().get_all(header::SET_COOKIE).iter().collect();
    assert_eq!(set_cookies.len(), 2);
    let body = parse(resp).await;
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["lease_id"], id_a);
    assert_eq!(results[0]["status"], 200);
    assert_eq!(results[0]["lease"]["lease_id"], id_a);
    assert_eq!(results[1]["lease_id"], id_b);
    assert_eq!(results[1]["status"], 200);
    assert_eq!(results[2]["lease_id"], "missing-lease");
    assert_eq!(results[2]["status"], 404);
    assert!(results[2]["lease"].is_null());

    state.kernel.dispose().await;
    fs::remove_dir_all(dir).unwrap();
}

#[path = "client_lease_scope_tests.rs"]
mod scopes;
