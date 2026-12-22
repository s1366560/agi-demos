//! HTTP checks for the client module graph, including browser cookie-only imports.
use super::*;
use agistack_vault_auth::{sign_session_token, AuthClaims};
use axum::response::Response;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::test]
async fn client_lease_listing_requires_a_real_principal_and_is_private() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    let url = "/api/v1/ui/leases";
    assert_eq!(fetch(&app, url, "").await.status(), 401);
    let reply = fetch(&app, url, &jwt).await;
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(parse(reply).await, json!([]));
    state.kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn spa_documents_bind_the_script_policy_to_each_response() {
    let (state, dir) = make_api_state("desktop", false);
    let web = dir.join("web");
    std::fs::create_dir_all(&web).unwrap();
    let html = r#"<meta property="csp-nonce" nonce="__AGISTACK_CSP_NONCE__"><script nonce="__AGISTACK_CSP_NONCE__"></script>"#;
    std::fs::write(web.join("index.html"), html).unwrap();
    std::fs::write(
        web.join("plugin-frame.html"),
        format!(r#"<meta name="agistack-plugin-frame" content="1">{html}"#),
    )
    .unwrap();
    std::fs::write(web.join("app.js"), "export default 1").unwrap();
    std::fs::write(web.join("other.html"), "<script>init()</script>").unwrap();
    let app = build_router(state, Some(web));
    let mut seen = std::collections::HashSet::new();
    for (path, status) in [
        ("/", 200),
        ("/", 200),
        ("/index.html", 200),
        ("/missing", 404),
    ] {
        let response = fetch(&app, path, "").await;
        assert_eq!(response.status(), status);
        let headers = response.headers();
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        let nonce = policy
            .split_once("'nonce-")
            .unwrap()
            .1
            .split_once('\'')
            .unwrap()
            .0;
        assert!(nonce.len() >= 22 && seen.insert(nonce.to_owned()));
        assert!(policy.contains("script-src 'self'"));
        assert!(!policy.contains("unsafe-"));
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert!(!headers.contains_key(header::LAST_MODIFIED));
        assert!(!headers.contains_key(header::ACCEPT_RANGES));
        let expected = html.replace("__AGISTACK_CSP_NONCE__", nonce);
        assert_eq!(headers[header::CONTENT_LENGTH], expected.len().to_string());
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(body, expected);
    }
    let guest = fetch(&app, "/plugin-frame.html", "").await;
    assert_eq!(guest.status(), 200);
    let policy = guest.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    let directives: Vec<_> = policy.split(';').map(str::trim).collect();
    assert!(directives.contains(&"sandbox allow-scripts allow-forms"));
    assert!(directives.contains(&"form-action 'none'"));
    assert!(directives.contains(&"default-src 'none'"));
    let head = app
        .clone()
        .oneshot(Request::head("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(
        head.headers()[header::CONTENT_LENGTH],
        html.len().to_string()
    );
    assert!(axum::body::to_bytes(head.into_body(), 0)
        .await
        .unwrap()
        .is_empty());
    let other = fetch(&app, "/other.html", "").await;
    assert!(!other
        .headers()
        .contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        axum::body::to_bytes(other.into_body(), 4096).await.unwrap(),
        "<script>init()</script>"
    );
    let asset = fetch(&app, "/app.js", "").await;
    assert_eq!(asset.status(), 200);
    assert!(!asset
        .headers()
        .contains_key(header::CONTENT_SECURITY_POLICY));
    assert_eq!(
        axum::body::to_bytes(asset.into_body(), 4096).await.unwrap(),
        "export default 1"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

async fn fetch(app: &Router, path: &str, credentials: &str) -> Response {
    let mut request = Request::builder().uri(path);
    if credentials.starts_with("Bearer ") {
        request = request.header(header::AUTHORIZATION, credentials);
    } else if !credentials.is_empty() {
        request = request.header(header::COOKIE, credentials);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn parse(response: Response) -> Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 262144)
            .await
            .unwrap(),
    )
    .unwrap()
}

fn session(state: &ApiState) -> String {
    state.identity.ensure_tenant("demo", "demo").unwrap();
    let (user, _) = state
        .identity
        .create_user(
            "client@example.test",
            "Client",
            &uuid::Uuid::new_v4().to_string(),
            "demo",
            TenantRole::Member,
        )
        .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = sign_session_token(
        &AuthClaims {
            user_id: user.id,
            tenant_id: "demo".into(),
            email: user.email,
            role: TenantRole::Member,
            session_id: uuid::Uuid::new_v4().to_string(),
            issued_at_secs: now,
            expires_at_secs: now + 90,
        },
        &state.jwt_secret,
    )
    .unwrap();
    format!("Bearer {token}")
}

async fn install(state: &ApiState, dir: &std::path::Path, id: &str, imports: &[&str]) {
    let pkg = dir.join(format!("fixture-{id}"));
    std::fs::create_dir_all(pkg.join("ui")).unwrap();
    std::fs::write(pkg.join("ui/main.mjs"), "export {Panel} from './part.mjs';").unwrap();
    std::fs::write(pkg.join("ui/part.mjs"), "export function Panel(){}").unwrap();
    std::fs::write(pkg.join("private.js"), "throw Error();").unwrap();
    let mut spec = json!({
        "schema_version":"2.1", "id":id, "name":"Test", "version":"1.0.0",
        "runtime":{"kind":"declarative"},
        "settings":{"schema":{"type":"object"},"secret_fields":["token"]},
        "permissions":{"required":["ui:client_module","ui:slot:header.actions"]},
        "ui":{"external_imports":imports, "slots":[{"slot":"header.actions","id":"panel",
            "title":"Panel", "renderer":"client_module","scope":"session_maybe",
            "entry":"ui/main.mjs","export_name":"Panel","match_key":"test"}]},
        "assets":{"ui_dir":"ui"}
    });
    if id == "ext.panels" {
        spec["permissions"]["required"] = json!([
            "ui:client_module",
            "ui:slot:rightbar.tab.body",
            "ui:slot:rightbar.guide",
            "ui:slot:workspace.rightbar",
            "ui:slot:workspace.bottom"
        ]);
        spec["ui"]["slots"] = json!([
            {"slot":"rightbar.tab.body","id":"preview","title":"Preview","scope":"session",
                "renderer":"client_module","entry":"ui/main.mjs","tab":{"locations":["right","float"]}},
            {"slot":"rightbar.guide","id":"preview","title":"Preview","scope":"session",
                "renderer":"client_module","entry":"ui/main.mjs"},
            {"slot":"workspace.rightbar","id":"layout","title":"Layout",
                "renderer":"client_module","entry":"ui/main.mjs"},
            {"slot":"workspace.bottom","id":"bottom","title":"Bottom",
                "renderer":"client_module","entry":"ui/main.mjs"}
        ]);
    }
    if id == "ext.actions" {
        spec["permissions"] = json!({
            "required":["ui:view","ui:client_module","ui:slot:header.actions","event:publish:ext.actions.click"],
            "declares":[{"id":"ext.actions:write","description":"Click","default_roles":["member"]}]
        });
        spec["events"] = json!({"publishes":[{"topic":"ext.actions.click","client_visible":true}]});
        spec["ui"]["settings_view"] = json!({"id":"prefs","title":"Preferences",
            "renderer":"client_module","entry":"ui/main.mjs"});
        spec["ui"]["commands"] =
            json!([{"id":"click","title":"Click","event_topic":"ext.actions.click"}]);
    }
    std::fs::write(pkg.join("agistack-plugin.json"), spec.to_string()).unwrap();
    let task = state
        .plugin_manager
        .enqueue_install(agistack_plugins::PluginInstallRequest {
            spec: pkg.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    for _ in 0..200 {
        let result = state.plugin_manager.tasks().get(&task.id).unwrap();
        match result.status {
            agistack_plugins::PluginTaskStatus::Done => return,
            agistack_plugins::PluginTaskStatus::Failed => panic!("{:?}", result.error),
            _ => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    panic!("install timeout");
}

#[tokio::test]
async fn sidebar_grants_gate_the_catalogue_and_its_module_graph_together() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let id = "ext.panels";
    install(&state, &dir, id, &[]).await;
    let app = build_router(state.clone(), None);
    let path = "/api/v1/ui/assembly";
    let snapshot = parse(fetch(&app, path, &jwt).await).await;
    let slots = snapshot["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 4);
    let s = slots.iter().find(|s| s.get("tab").is_some()).unwrap();
    assert_eq!(s["plugin_id"], id);
    assert_eq!(s["tab"]["locations"], json!(["right", "float"]));
    assert_eq!(s["tab"]["default_location"], "right");
    assert!(s["module_url"].is_string());

    let permissions = state.kernel.permissions();
    let grants = permissions.plugin_grants(id);
    for denied in [
        vec!["ui:client_module"],
        vec!["ui:slot:workspace.rightbar", "ui:slot:rightbar.tab.body"],
    ] {
        permissions.set_plugin_grants(
            id,
            grants
                .iter()
                .filter(|s| !denied.contains(&s.as_str()))
                .cloned(),
        );
        assert_eq!(
            parse(fetch(&app, path, &jwt).await).await["slots"],
            json!([])
        );
        assert_eq!(
            parse(fetch(&app, "/api/v1/ui/boot-graph", &jwt).await).await["plugins"],
            json!([])
        );
    }
    permissions.set_plugin_grants(id, grants);
    assert_eq!(
        parse(fetch(&app, path, &jwt).await).await["slots"],
        snapshot["slots"]
    );
    state.kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn graph_issues_read_only_tickets_for_current_grants_and_revisions() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    install(&state, &dir, "ext.test", &["react"]).await;
    let app = build_router(state.clone(), None);
    let graph = "/api/v1/ui/boot-graph";
    assert_eq!(fetch(&app, graph, "").await.status(), 401);
    let response = fetch(&app, graph, &jwt).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    for flag in [
        "HttpOnly",
        "SameSite=Strict",
        "Path=/api/v1/plugins/",
        "Max-Age=",
    ] {
        assert!(cookie.contains(flag));
    }
    let ticket = cookie.split(';').next().unwrap();
    let plugins = parse(response).await["plugins"].clone();
    let row = &plugins[0];
    assert_eq!(row["plugin_id"], "ext.test");
    assert_eq!(row["version"], "1.0.0");
    let rev = row["rev"].as_str().unwrap();
    assert_eq!(rev.len(), 64);
    let url = row["entries"][0].as_str().unwrap();
    assert_eq!(
        url,
        format!("/api/v1/plugins/ext.test/modules/{rev}/ui/main.mjs")
    );
    let assembly = parse(fetch(&app, "/api/v1/ui/assembly", &jwt).await).await;
    let slot = &assembly["slots"][0];
    assert_eq!(slot["scope"], "session_maybe");
    assert_eq!(slot["export_name"], "Panel");
    assert_eq!(slot["match_key"], "test");
    assert!(slot["module_url"].as_str().unwrap().ends_with(rev));
    assert_eq!(fetch(&app, url, "").await.status(), 401);
    let chunk = url.replace("main.mjs", "part.mjs");
    assert_eq!(fetch(&app, &chunk, ticket).await.status(), 200);
    for denied in [
        graph,
        "/api/v1/plugins",
        "/api/v1/plugins/ext.test/config",
        "/api/v1/plugins/ext.test/assets/private.js",
    ] {
        assert_eq!(fetch(&app, denied, ticket).await.status(), 401);
    }
    for invalid in [
        url.replace("ui/main.mjs", "private.js"),
        url.replace(rev, &"0".repeat(64)),
        url.replace("ext.test", "ext.other"),
    ] {
        assert!(!fetch(&app, &invalid, ticket).await.status().is_success());
    }
    let combo = format!("/api/v1/plugins/combo.mjs?entries=ext.test@{rev}");
    let response = fetch(&app, &combo, ticket).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, max-age=31536000, immutable"
    );
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&body).contains(url));
    let map = parse(fetch(&app, &combo.replace("mjs?", "mjs.map?"), ticket).await).await;
    assert_eq!(map["version"], 3);
    assert_eq!(map["sections"][0]["offset"]["line"], 0);
    assert_eq!(
        fetch(&app, &format!("{combo}{}", "x".repeat(3072)), ticket)
            .await
            .status(),
        414
    );
    state.kernel.permissions().revoke_plugin_grants("ext.test");
    assert!(!fetch(&app, &chunk, ticket).await.status().is_success());
    assert!(!fetch(&app, &combo, ticket).await.status().is_success());
    assert_eq!(
        parse(fetch(&app, graph, &jwt).await).await["plugins"],
        json!([])
    );
    state.kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn missing_cyclic_or_revoked_dependencies_cannot_load_dependent_modules() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let app = build_router(state.clone(), None);
    let graph = "/api/v1/ui/boot-graph";
    install(&state, &dir, "ext.app", &["ext.lib"]).await;
    install(&state, &dir, "cycle.a", &["cycle.b"]).await;
    install(&state, &dir, "cycle.b", &["cycle.a"]).await;
    assert_eq!(
        parse(fetch(&app, graph, &jwt).await).await["plugins"],
        json!([])
    );
    install(&state, &dir, "ext.lib", &["react"]).await;
    let response = fetch(&app, graph, &jwt).await;
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    let ticket = cookie.split(';').next().unwrap();
    let rows = parse(response).await["plugins"].clone();
    assert_eq!(rows[0]["plugin_id"], "ext.lib");
    assert_eq!(rows[1]["plugin_id"], "ext.app");
    let url = rows[1]["entries"][0].as_str().unwrap();
    assert_eq!(fetch(&app, url, ticket).await.status(), 200);
    state
        .kernel
        .permissions()
        .set_plugin_grants("ext.lib", ["ui:client_module".into()]);
    assert_eq!(fetch(&app, url, ticket).await.status(), 404);
    assert_eq!(
        parse(fetch(&app, graph, &jwt).await).await["plugins"],
        json!([])
    );
    state.kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn graph_redacts_scoped_config_and_rejects_modified_chunks_and_demoted_sessions() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    install(&state, &dir, "ext.account", &[]).await;
    let principal = state
        .resolve_principal(Some(&jwt), None, None, "/api/v1/ui/boot-graph")
        .unwrap();
    let settings = state.kernel.context().settings();
    for tenant in ["other", "demo"] {
        settings
            .set_scoped_override(
                "plugin:ext.account",
                agistack_runtime::SettingsScopeKey::Tenant {
                    tenant_id: tenant.into(),
                },
                json!({"owner":tenant,"token":"hidden"}),
            )
            .unwrap();
    }
    let app = build_router(state.clone(), None);
    let graph = "/api/v1/ui/boot-graph";
    let response = fetch(&app, graph, &jwt).await;
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_owned();
    let ticket = cookie.split(';').next().unwrap();
    let row = &parse(response).await["plugins"][0];
    assert_eq!(row["config"], json!({"owner":"demo","token":"[REDACTED]"}));
    let entry = row["entries"][0].as_str().unwrap();
    let chunk = entry.replace("main.mjs", "part.mjs");
    assert_eq!(fetch(&app, &chunk, ticket).await.status(), 200);
    let file = dir.join("profiles/cloud/installed/ext.account/ui/part.mjs");
    std::fs::write(file, "export const changed=true;").unwrap();
    assert_eq!(fetch(&app, &chunk, ticket).await.status(), 404);
    state
        .identity
        .assign_membership("demo", &principal.user_id, TenantRole::Viewer)
        .unwrap();
    assert_eq!(fetch(&app, entry, ticket).await.status(), 401);
    assert_eq!(fetch(&app, graph, &jwt).await.status(), 401);
    state.kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn ui_commands_are_authorized_per_instance_and_settings_use_the_same_revision() {
    let (state, dir) = make_api_state("cloud", true);
    let jwt = session(&state);
    let id = "ext.actions";
    install(&state, &dir, id, &[]).await;
    let app = build_router(state.clone(), None);
    let snapshot = parse(fetch(&app, "/api/v1/ui/assembly", &jwt).await).await;
    let generation = snapshot["plugin_generations"][id].as_str().unwrap();
    let settings = &snapshot["settings_sections"][0];
    assert!(settings["settings_module_url"].is_string());
    assert_eq!(
        settings["settings_module_url"],
        snapshot["slots"][0]["module_url"]
    );
    let send = |generation: &str, topic: &str| {
        let req = Request::post(format!("/api/v1/ui/plugins/{id}/events"))
            .header(header::AUTHORIZATION, &jwt)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-agistack-plugin-generation", generation)
            .body(Body::from(json!({"topic": topic,"payload":{}}).to_string()))
            .unwrap();
        app.clone().oneshot(req)
    };
    assert_eq!(
        send(generation, "ext.actions.click")
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        send("invalid", "ext.actions.click").await.unwrap().status(),
        409
    );
    assert_eq!(
        send(generation, "ext.actions.other")
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        send(generation, "host.plugin.activated")
            .await
            .unwrap()
            .status(),
        403
    );
    state
        .kernel
        .permissions()
        .set_plugin_grants(id, ["ui:client_module".into()]);
    assert_eq!(
        send(generation, "ext.actions.click")
            .await
            .unwrap()
            .status(),
        403
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[path = "client_lease_tests.rs"]
mod leases;

#[path = "client_replica_tests.rs"]
mod replica;
