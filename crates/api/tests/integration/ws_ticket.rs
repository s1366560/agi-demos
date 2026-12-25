//! End-to-end integration tests for `POST /api/v1/ws/ticket` and one-time ticket
//! authentication across `/api/v1/ws` and `/api/v1/p/{plugin_id}/ws/{*rest}`.

use std::sync::Arc;
use std::time::Duration;

use agistack_api::state::HostWsRegistry;
use agistack_api::{build_router, ApiState, WsTicketStore};
use agistack_plugins::PluginManager;
use agistack_runtime::PluginFactory;
use agistack_runtime::{
    route_handler, DeclaredPermission, EffectStack, HostKernel, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext, RouteAuthMode,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole, TenantUserStore};
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tower::ServiceExt;

use crate::common;
use common::NoopWasmJsExecutor;

struct DemoWsPlugin;

impl DemoWsPlugin {
    fn manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "demo.ws",
            "Demo WS Plugin",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            "route:register:/ping".into(),
            "route:register:/opt-echo".into(),
        ];
        m.permissions.declares.push(DeclaredPermission {
            id: "demo.ws:exec".into(),
            description: "Execute on demo WS".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        });
        m.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: "GET".into(),
            path: "/ping".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Authenticated HTTP ping".into(),
            request_schema: None,
            response_schema: None,
        });
        m.routes.push(PluginRouteSpec {
            response_mode: Default::default(),
            method: "GET".into(),
            path: "/opt-echo".into(),
            auth: RouteAuthMode::Optional,
            permission: None,
            description: "Optional-auth HTTP echo".into(),
            request_schema: None,
            response_schema: None,
        });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for DemoWsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.routes_register(
            "GET",
            "/ping",
            route_handler(|req| async move {
                PluginHttpResponse::ok_json(&json!({
                    "ok": true,
                    "tenant": req.principal.tenant_id,
                    "user": req.principal.user_id,
                    "query": req.query,
                }))
            }),
        )?;
        host.routes_register(
            "GET",
            "/opt-echo",
            route_handler(|req| async move {
                PluginHttpResponse::ok_json(&json!({
                    "ok": true,
                    "auth_method": req.principal.auth_method,
                    "query": req.query,
                }))
            }),
        )?;
        Ok(())
    }
}

struct DemoWsFactory;
impl PluginFactory for DemoWsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DemoWsPlugin::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DemoWsPlugin)
    }
}

async fn raw_ws_upgrade_status(
    addr: std::net::SocketAddr,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "GET {path_and_query} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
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
}

async fn mint_ticket_http(
    app: &axum::Router,
    header_name: Option<&str>,
    header_val: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut builder = Request::builder().method("POST").uri("/api/v1/ws/ticket");
    if let (Some(k), Some(v)) = (header_name, header_val) {
        builder = builder.header(k, v);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let cache_control = resp
        .headers()
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, cache_control, body)
}

#[tokio::test]
async fn ws_ticket_auth_matrix_single_use_expiry_rbac_http_isolation_and_concurrency() {
    let dir = std::env::temp_dir().join(format!("agistack-ws-ticket-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let kernel = HostKernel::new("cloud");
    let ws_registry = HostWsRegistry::new();
    let ws_effects = EffectStack::new();
    let seen_principals: Arc<Mutex<Vec<PrincipalContext>>> = Arc::new(Mutex::new(Vec::new()));

    {
        let seen = Arc::clone(&seen_principals);
        ws_registry.register(
            "demo.ws",
            "/exec/{id}",
            RouteAuthMode::Required,
            Some("demo.ws:exec".to_string()),
            Arc::new(move |_sock, _params, principal| {
                let s = Arc::clone(&seen);
                Box::pin(async move {
                    s.lock().await.push(principal);
                })
            }),
            &ws_effects,
        );
    }
    ws_registry.register(
        "demo.ws",
        "/opt",
        RouteAuthMode::Optional,
        None,
        Arc::new(|_sock, _params, _principal| Box::pin(async {})),
        &ws_effects,
    );

    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    pm.register_native_plugin(Arc::new(DemoWsFactory));
    pm.bootstrap_all(&["demo.ws".to_string()]).await;

    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity
        .bootstrap_superadmin_if_empty("root@cloud.test", "Root", "Str0ngRootPass!", "default")
        .unwrap();
    identity.ensure_tenant("acme", "Acme Corp").unwrap();
    let (viewer, _) = identity
        .create_user(
            "viewer@acme.test",
            "Viewer",
            "Str0ngViewPass!",
            "acme",
            TenantRole::Viewer,
        )
        .unwrap();
    let (member, _) = identity
        .create_user(
            "member@acme.test",
            "Member",
            "Str0ngMembPass!",
            "acme",
            TenantRole::Member,
        )
        .unwrap();
    let (_, member_key) = identity
        .mint_tenant_api_key("acme", &member.id, "m-key", TenantRole::Member)
        .unwrap();

    let jwt_secret = b"0123456789abcdef0123456789abcdef".to_vec();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let viewer_jwt = sign_session_token(
        &AuthClaims {
            user_id: viewer.id.clone(),
            tenant_id: "acme".into(),
            email: viewer.email.clone(),
            role: TenantRole::Viewer,
            session_id: "sess-viewer".into(),
            issued_at_secs: now_secs,
            expires_at_secs: now_secs + 3600,
        },
        &jwt_secret,
    )
    .unwrap();
    let member_jwt = sign_session_token(
        &AuthClaims {
            user_id: member.id.clone(),
            tenant_id: "acme".into(),
            email: member.email.clone(),
            role: TenantRole::Member,
            session_id: "sess-member".into(),
            issued_at_secs: now_secs,
            expires_at_secs: now_secs + 3600,
        },
        &jwt_secret,
    )
    .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), pm, identity)
        .with_ws_registry(ws_registry)
        .with_jwt_secret(jwt_secret)
        .with_require_auth(true);
    let app = build_router(state, None);

    // 1. Auth matrix on POST /api/v1/ws/ticket & GET -> 405.
    assert_eq!(
        mint_ticket_http(&app, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        mint_ticket_http(&app, Some("authorization"), Some("Bearer bogus-jwt"))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/ws/ticket")
                .header("authorization", format!("Bearer {member_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::METHOD_NOT_ALLOWED);

    let (st, cc, viewer_body) = mint_ticket_http(
        &app,
        Some("authorization"),
        Some(&format!("Bearer {viewer_jwt}")),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cc.as_deref(), Some("no-store"));
    let viewer_ticket = viewer_body["ticket"].as_str().unwrap().to_string();
    assert_eq!(viewer_ticket.len(), 43);
    assert_eq!(viewer_body["expires_in_secs"], 30);

    let (st, cc, key_body) =
        mint_ticket_http(&app, Some("x-api-key"), Some(&member_key.plaintext_once)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cc.as_deref(), Some("no-store"));
    let member_ticket_1 = key_body["ticket"].as_str().unwrap().to_string();

    // 2. Live TCP upgrades on /api/v1/ws and /api/v1/p/demo.ws/ws/*.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_app = app.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, srv_app).await;
    });

    // 2a. Valid ?ticket= succeeds with 101 on /api/v1/ws; replay returns 401; cross-endpoint replay returns 401.
    let ok_main =
        raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={member_ticket_1}"), &[]).await;
    assert!(ok_main.starts_with("HTTP/1.1 101"), "got {ok_main}");
    let replay_main =
        raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={member_ticket_1}"), &[]).await;
    assert!(replay_main.starts_with("HTTP/1.1 401"), "got {replay_main}");
    let replay_plugin = raw_ws_upgrade_status(
        addr,
        &format!("/api/v1/p/demo.ws/ws/exec/t1?ticket={member_ticket_1}"),
        &[],
    )
    .await;
    assert!(
        replay_plugin.starts_with("HTTP/1.1 401"),
        "got {replay_plugin}"
    );

    // 2b. Forged, empty, and legacy ?token=<jwt> ALL return 401!
    for bad_path in [
        "/api/v1/ws?ticket=forged-ticket-value".to_string(),
        "/api/v1/ws?ticket=".to_string(),
        format!("/api/v1/ws?token={member_jwt}"),
        format!("/api/v1/p/demo.ws/ws/exec/t1?token={member_jwt}"),
        "/api/v1/p/demo.ws/ws/opt?ticket=forged".to_string(),
        "/api/v1/p/demo.ws/ws/nonexistent?ticket=forged".to_string(),
    ] {
        let line = raw_ws_upgrade_status(addr, &bad_path, &[]).await;
        assert!(
            line.starts_with("HTTP/1.1 401"),
            "expected 401 for {bad_path}, got {line}"
        );
    }

    // 2b-ii. Bogus ?ticket= MUST fail closed (401) EVEN alongside valid Bearer or X-Api-Key headers.
    let bearer_hdr = format!("Bearer {member_jwt}");
    for (ws_path, hdr_name, hdr_val) in [
        (
            "/api/v1/ws?ticket=bogus",
            "Authorization",
            bearer_hdr.as_str(),
        ),
        (
            "/api/v1/p/demo.ws/ws/exec/t1?ticket=bogus",
            "Authorization",
            bearer_hdr.as_str(),
        ),
        (
            "/api/v1/ws?ticket=bogus",
            "X-Api-Key",
            member_key.plaintext_once.as_str(),
        ),
    ] {
        let line = raw_ws_upgrade_status(addr, ws_path, &[(hdr_name, hdr_val)]).await;
        assert!(
            line.starts_with("HTTP/1.1 401"),
            "bogus ?ticket= with valid {hdr_name} header on {ws_path} must fail closed with 401, got {line}"
        );
    }

    // 2c. Header auth (X-Api-Key) without ?ticket= continues working.
    let hdr_ok = raw_ws_upgrade_status(
        addr,
        "/api/v1/ws",
        &[("X-Api-Key", member_key.plaintext_once.as_str())],
    )
    .await;
    assert!(hdr_ok.starts_with("HTTP/1.1 101"), "got {hdr_ok}");

    // 2d. Viewer ticket on permission-gated plugin WS returns 403 AND consumes ticket (replay -> 401).
    let rbac_403 = raw_ws_upgrade_status(
        addr,
        &format!("/api/v1/p/demo.ws/ws/exec/t1?ticket={viewer_ticket}"),
        &[],
    )
    .await;
    assert!(rbac_403.starts_with("HTTP/1.1 403"), "got {rbac_403}");
    let after_403 =
        raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={viewer_ticket}"), &[]).await;
    assert!(
        after_403.starts_with("HTTP/1.1 401"),
        "ticket consumed on 403 must not be replayable, got {after_403}"
    );

    // 2e. Regular HTTP plugin route MUST reject ?ticket= with 401 AND NOT consume the ticket!
    let (_, _, t_http_body) = mint_ticket_http(
        &app,
        Some("authorization"),
        Some(&format!("Bearer {member_jwt}")),
    )
    .await;
    let t_http = t_http_body["ticket"].as_str().unwrap().to_string();
    let http_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/p/demo.ws/ping?ticket={t_http}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(http_resp.status(), StatusCode::UNAUTHORIZED);
    // Ticket MUST still be unconsumed and valid for plugin WS upgrade!
    let plugin_ws_ok = raw_ws_upgrade_status(
        addr,
        &format!("/api/v1/p/demo.ws/ws/exec/t1?ticket={t_http}"),
        &[],
    )
    .await;
    assert!(
        plugin_ws_ok.starts_with("HTTP/1.1 101"),
        "HTTP route must not consume WS ticket, got {plugin_ws_ok}"
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    {
        let seen = seen_principals.lock().await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].tenant_id, "acme");
        assert_eq!(seen[0].user_id, member.id);
        assert_eq!(seen[0].auth_method, "jwt");
    }

    // 2f. Credential query params (ticket, token, api_key, access_token — any casing) MUST be
    //     redacted from PluginHttpRequest.query on BOTH Required and Optional HTTP plugin routes,
    //     while leaving the live WS ticket unconsumed and valid for a subsequent WS upgrade.
    let (_, _, t_redact_body) = mint_ticket_http(
        &app,
        Some("authorization"),
        Some(&format!("Bearer {member_jwt}")),
    )
    .await;
    let t_redact = t_redact_body["ticket"].as_str().unwrap().to_string();

    let auth_http_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/p/demo.ws/ping?ticket={t_redact}&token=leaked-jwt&api_key=as_sk_leak&access_token=oauth-leak&safe=ok"
                ))
                .header("authorization", format!("Bearer {member_jwt}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_http_resp.status(), StatusCode::OK);
    let auth_http_bytes = axum::body::to_bytes(auth_http_resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let auth_http_json: Value = serde_json::from_slice(&auth_http_bytes).unwrap();
    assert_eq!(
        auth_http_json["query"],
        json!({ "safe": "ok" }),
        "authenticated plugin route must strip credential query params: {auth_http_json}"
    );

    let opt_http_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/p/demo.ws/opt-echo?Ticket={t_redact}&TOKEN=leaked-jwt&API_KEY=as_sk_leak&Access_Token=oauth-leak&safe=ok"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(opt_http_resp.status(), StatusCode::OK);
    let opt_http_bytes = axum::body::to_bytes(opt_http_resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let opt_http_json: Value = serde_json::from_slice(&opt_http_bytes).unwrap();
    assert_eq!(
        opt_http_json["query"],
        json!({ "safe": "ok" }),
        "optional-auth plugin route must strip credential query params (case-insensitive): {opt_http_json}"
    );

    // Live WS ticket MUST still be unconsumed and succeed with 101 on subsequent WS upgrade.
    let unconsumed_ws =
        raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={t_redact}"), &[]).await;
    assert!(
        unconsumed_ws.starts_with("HTTP/1.1 101"),
        "WS ticket passed to HTTP plugin routes must remain unconsumed for WS upgrade, got {unconsumed_ws}"
    );

    // 3. 8-way concurrent single-use race test: strictly 1 gets 101, 7 get 401.
    let (_, _, race_body) = mint_ticket_http(
        &app,
        Some("authorization"),
        Some(&format!("Bearer {member_jwt}")),
    )
    .await;
    let race_ticket = race_body["ticket"].as_str().unwrap().to_string();
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let tk = race_ticket.clone();
        tasks.push(tokio::spawn(async move {
            raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={tk}"), &[]).await
        }));
    }
    let mut ok_count = 0usize;
    let mut unauth_count = 0usize;
    for t in tasks {
        let line = t.await.unwrap();
        if line.starts_with("HTTP/1.1 101") {
            ok_count += 1;
        } else if line.starts_with("HTTP/1.1 401") {
            unauth_count += 1;
        }
    }
    assert_eq!((ok_count, unauth_count), (1, 7));

    srv.abort();
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ws_ticket_expiry_desktop_ipc_and_local_fail_closed_when_ticket_invalid() {
    let dir = std::env::temp_dir().join(format!("agistack-ws-tkt-exp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    // 1. Desktop IPC mode: rejects wrong/missing secret (401), accepts X-AgiStack-IPC-Secret (200),
    //    rejects legacy ?token=<ipc_secret> (401), and preserves local_ipc principal on ticket.
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &dir,
        desktop_kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let desktop_id = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let short_store = WsTicketStore::with_limits(Duration::from_millis(40), 64);
    let desktop_state = ApiState::new("desktop", desktop_kernel.clone(), desktop_pm, desktop_id)
        .with_ipc_secret("ipc-secret-xyz")
        .with_ws_tickets(short_store);
    let desktop_app = build_router(desktop_state, None);

    assert_eq!(
        mint_ticket_http(&desktop_app, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        mint_ticket_http(&desktop_app, Some("x-agistack-ipc-secret"), Some("wrong"))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (st, _, body) = mint_ticket_http(
        &desktop_app,
        Some("x-agistack-ipc-secret"),
        Some("ipc-secret-xyz"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let exp_ticket = body["ticket"].as_str().unwrap().to_string();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let d_app = desktop_app.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, d_app).await;
    });

    // Legacy ?token=<ipc_secret> MUST return 401; header IPC secret still works (101).
    assert!(
        raw_ws_upgrade_status(addr, "/api/v1/ws?token=ipc-secret-xyz", &[])
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(raw_ws_upgrade_status(
        addr,
        "/api/v1/ws",
        &[("X-AgiStack-IPC-Secret", "ipc-secret-xyz")]
    )
    .await
    .starts_with("HTTP/1.1 101"));

    // Wait past 40ms TTL -> expired ticket MUST return 401.
    tokio::time::sleep(Duration::from_millis(65)).await;
    assert!(
        raw_ws_upgrade_status(addr, &format!("/api/v1/ws?ticket={exp_ticket}"), &[])
            .await
            .starts_with("HTTP/1.1 401")
    );
    srv.abort();
    desktop_kernel.dispose().await;

    // 2. Local unauthenticated mode (require_auth=false, ipc_secret=None):
    //    - POST /api/v1/ws/ticket succeeds (local_ipc)
    //    - WS without ?ticket= succeeds (101)
    //    - WS with forged/empty/expired ?ticket= MUST STILL FAIL CLOSED WITH 401!
    let local_kernel = HostKernel::new("desktop");
    let local_pm = PluginManager::new(
        "desktop",
        &dir,
        local_kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let local_id = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let local_state = ApiState::new("desktop", local_kernel.clone(), local_pm, local_id)
        .with_ws_tickets(WsTicketStore::with_limits(Duration::from_millis(40), 64));
    let local_app = build_router(local_state, None);
    let (lst, _, lbody) = mint_ticket_http(&local_app, None, None).await;
    assert_eq!(lst, StatusCode::OK);
    let local_exp_ticket = lbody["ticket"].as_str().unwrap().to_string();

    let l_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_addr = l_listener.local_addr().unwrap();
    let l_app_bg = local_app.clone();
    let l_srv = tokio::spawn(async move {
        let _ = axum::serve(l_listener, l_app_bg).await;
    });

    assert!(raw_ws_upgrade_status(l_addr, "/api/v1/ws", &[])
        .await
        .starts_with("HTTP/1.1 101"));
    assert!(
        raw_ws_upgrade_status(l_addr, "/api/v1/ws?ticket=bogus", &[])
            .await
            .starts_with("HTTP/1.1 401")
    );
    assert!(raw_ws_upgrade_status(l_addr, "/api/v1/ws?ticket=", &[])
        .await
        .starts_with("HTTP/1.1 401"));
    tokio::time::sleep(Duration::from_millis(65)).await;
    assert!(raw_ws_upgrade_status(
        l_addr,
        &format!("/api/v1/ws?ticket={local_exp_ticket}"),
        &[]
    )
    .await
    .starts_with("HTTP/1.1 401"));

    l_srv.abort();
    local_kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
