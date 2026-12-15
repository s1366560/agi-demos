//! Integration tests for M3a `crates/api` contracts:
//! 1. `GET /api/v1/plugins/{id}/config` (200 redacted, 404 unknown, 403 non-superadmin)
//!    and `PUT /api/v1/plugins/{id}/config` vault-backed secret persistence.
//! 2. `ScopedWsPort` (`ScopedHostApi::ws_register`) Axum WebSocket upgrade bridge,
//!    one-time ticket auth, query scrubbing, `/api/v1/routes` listing, and auto-cleanup on unload.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_api::{build_router, ApiState};
use agistack_plugins::PluginManager;
use agistack_runtime::PluginFactory;
use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PluginWsSession,
    RouteAuthMode, RuntimeResult, ScopedHostApi, ScopedSecretPort, WsFrame, ZeroPrivilegePlugin,
};
use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole, TenantUserStore};
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

mod common;
use common::NoopWasmJsExecutor;

#[derive(Default)]
struct MemoryVaultPort {
    records: RwLock<BTreeMap<(String, String, String), String>>,
}

#[async_trait]
impl ScopedSecretPort for MemoryVaultPort {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        Ok(self
            .records
            .read()
            .unwrap()
            .get(&(tenant_id.into(), plugin_id.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.records.write().unwrap().insert(
            (tenant_id.into(), plugin_id.into(), key.into()),
            value.into(),
        );
        Ok(())
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        Ok(self
            .records
            .write()
            .unwrap()
            .remove(&(tenant_id.into(), plugin_id.into(), key.into()))
            .is_some())
    }
}

struct DemoWsAndConfigPlugin;

impl DemoWsAndConfigPlugin {
    fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "ext.m3a.wsconfig",
            "M3a WS & Config Plugin",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["route:register:/echo/*".into()];
        m.routes.push(PluginRouteSpec {
            response_mode: agistack_runtime::RouteResponseMode::DuplexWs,
            method: "WS".into(),
            path: "/echo/{room}".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Echo WS room".into(),
            request_schema: None,
            response_schema: None,
        });
        m.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "label": { "type": "string" },
                "webhook_secret": { "type": "string", "format": "password" }
            }
        }));
        m.settings.defaults = json!({ "label": "default", "webhook_secret": "" });
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for DemoWsAndConfigPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.ws_register(
            "/echo/{room}",
            RouteAuthMode::Required,
            None,
            Arc::new(|mut session: PluginWsSession| {
                Box::pin(async move {
                    let room = session.param("room").unwrap_or("none").to_string();
                    let has_ticket = session.query.contains_key("ticket");
                    let safe_q = session.query.get("mode").cloned().unwrap_or_default();
                    while let Some(frame) = session.stream.next_frame().await {
                        match frame {
                            WsFrame::Text(txt) => {
                                let reply = json!({
                                    "room": room,
                                    "echo": txt,
                                    "has_ticket": has_ticket,
                                    "mode": safe_q,
                                    "tenant": session.principal.tenant_id,
                                })
                                .to_string();
                                if session.sink.send_frame(WsFrame::Text(reply)).await.is_err() {
                                    break;
                                }
                            }
                            WsFrame::Close => break,
                            WsFrame::Binary(_) => {}
                        }
                    }
                    let _ = session.sink.close().await;
                })
            }),
        )?;
        Ok(())
    }
}

struct DemoFactory;

impl PluginFactory for DemoFactory {
    fn manifest(&self) -> PluginManifestV2 {
        DemoWsAndConfigPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(DemoWsAndConfigPlugin)
    }
}

async fn send_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        b = b.header("authorization", format!("Bearer {tok}"));
    }
    let req = if let Some(v) = body {
        b.header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

async fn ws_handshake(addr: std::net::SocketAddr, path_and_query: &str) -> (u16, TcpStream) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path_and_query} HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !resp_buf.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).await.unwrap();
        if n == 0 {
            break;
        }
        resp_buf.push(byte[0]);
    }
    let header_str = String::from_utf8_lossy(&resp_buf);
    let status = header_str
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, stream)
}

async fn ws_send_masked_text(stream: &mut TcpStream, text: &str) {
    let payload = text.as_bytes();
    assert!(payload.len() < 126);
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = Vec::with_capacity(6 + payload.len());
    frame.push(0x81); // FIN + Text
    frame.push(0x80 | (payload.len() as u8)); // MASKED + len
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).await.unwrap();
}

async fn ws_read_server_text(stream: &mut TcpStream) -> String {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).await.unwrap();
    assert_eq!(hdr[0] & 0x0F, 0x01, "expected text frame");
    let raw_len = (hdr[1] & 0x7F) as usize;
    let payload_len = if raw_len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext).await.unwrap();
        u16::from_be_bytes(ext) as usize
    } else {
        raw_len
    };
    let mut buf = vec![0u8; payload_len];
    stream.read_exact(&mut buf).await.unwrap();
    String::from_utf8(buf).unwrap()
}

#[tokio::test]
async fn get_plugin_config_redacts_secrets_and_scoped_ws_bridges_axum_end_to_end() {
    let dir = std::env::temp_dir().join(format!("agistack-api-m3a-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let vault = Arc::new(MemoryVaultPort::default());
    let kernel = HostKernel::new("cloud");
    kernel.attach_secret_port(Arc::clone(&vault) as Arc<dyn ScopedSecretPort>);

    let pm = PluginManager::new("cloud", &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    pm.register_native_plugin(Arc::new(DemoFactory));
    pm.bootstrap_all(&["ext.m3a.wsconfig".into()]).await;

    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let secret = b"super-strong-m3a-test-signing-key-0123456789".to_vec();
    let (sa, _) = identity
        .create_user(
            "root@test.local",
            "Root",
            "pass1234",
            "default",
            TenantRole::Superadmin,
        )
        .unwrap();
    let (member, _) = identity
        .create_user(
            "mem@test.local",
            "Mem",
            "pass1234",
            "default",
            TenantRole::Member,
        )
        .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), Arc::clone(&pm), identity)
        .with_require_auth(true)
        .with_jwt_secret(secret);

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let sa_tok = sign_session_token(
        &AuthClaims {
            session_id: "sess-sa".into(),
            user_id: sa.id,
            tenant_id: "default".into(),
            email: sa.email,
            role: TenantRole::Superadmin,
            issued_at_secs: now_secs,
            expires_at_secs: now_secs + 3600,
        },
        &state.jwt_secret,
    )
    .unwrap();
    let mem_tok = sign_session_token(
        &AuthClaims {
            session_id: "sess-mem".into(),
            user_id: member.id,
            tenant_id: "default".into(),
            email: member.email,
            role: TenantRole::Member,
            issued_at_secs: now_secs,
            expires_at_secs: now_secs + 3600,
        },
        &state.jwt_secret,
    )
    .unwrap();
    let app = build_router(state, None);

    // 1. PUT + GET /api/v1/plugins/{id}/config redacts password-format secret and stores in vault.
    let (st, put_resp) = send_req(
        &app,
        "PUT",
        "/api/v1/plugins/ext.m3a.wsconfig/config",
        Some(&sa_tok),
        Some(json!({ "config": { "label": "prod", "webhook_secret": "whsec_999" } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{put_resp}");
    assert_eq!(put_resp["config"]["webhook_secret"], "[REDACTED]");

    let (st, get_resp) = send_req(
        &app,
        "GET",
        "/api/v1/plugins/ext.m3a.wsconfig/config",
        Some(&sa_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{get_resp}");
    assert_eq!(get_resp["label"], "prod");
    assert_eq!(get_resp["webhook_secret"], "[REDACTED]");
    assert!(!get_resp.to_string().contains("whsec_999"));

    let (status, snapshot) = send_req(
        &app,
        "GET",
        "/api/v1/plugins/ext.m3a.wsconfig/config?versioned=true",
        Some(&sa_tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot, put_resp);
    assert_eq!(snapshot["applied"], true);
    let (status, conflict) = send_req(
        &app,
        "PUT",
        "/api/v1/plugins/ext.m3a.wsconfig/config",
        Some(&sa_tok),
        Some(json!({ "expected_revision": 0, "config": { "label": "stale", "webhook_secret": "private_stale" } })),
    ).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["failure"]["code"], "CONFIG_CONFLICT");
    assert!(!conflict.to_string().contains("private_stale"));
    // 404 on unknown plugin; 403 for non-superadmin.
    let (st_404, _) = send_req(
        &app,
        "GET",
        "/api/v1/plugins/nonexistent.plugin/config",
        Some(&sa_tok),
        None,
    )
    .await;
    assert_eq!(st_404, StatusCode::NOT_FOUND);

    let (st_403, _) = send_req(
        &app,
        "GET",
        "/api/v1/plugins/ext.m3a.wsconfig/config",
        Some(&mem_tok),
        None,
    )
    .await;
    assert_eq!(st_403, StatusCode::FORBIDDEN);

    // 2. GET /api/v1/routes includes the WS route registered via ScopedWsPort!
    let (st_routes, routes) = send_req(&app, "GET", "/api/v1/routes", Some(&sa_tok), None).await;
    assert_eq!(st_routes, StatusCode::OK);
    assert!(routes.as_array().unwrap().iter().any(|r| {
        r["plugin_id"] == "ext.m3a.wsconfig"
            && r["method"] == "WS"
            && r["full_path"] == "/api/v1/p/ext.m3a.wsconfig/ws/echo/{room}"
    }));

    // 3. Real TCP Axum WS upgrade via ScopedWsPort using one-time ?ticket= (ZERO HostWsRegistry!).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_app = app.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, srv_app).await;
    });

    // Unauthenticated upgrade MUST fail with 401.
    let (unauth_st, _) = ws_handshake(addr, "/api/v1/p/ext.m3a.wsconfig/ws/echo/lobby").await;
    assert_eq!(unauth_st, 401);

    // Issue one-time WS ticket and connect!
    let (st_tkt, tkt_body) = send_req(&app, "POST", "/api/v1/ws/ticket", Some(&sa_tok), None).await;
    assert_eq!(st_tkt, StatusCode::OK, "{tkt_body}");
    let ticket = tkt_body["ticket"].as_str().unwrap();

    let (ok_st, mut stream) = ws_handshake(
        addr,
        &format!("/api/v1/p/ext.m3a.wsconfig/ws/echo/lobby?ticket={ticket}&mode=fast"),
    )
    .await;
    assert_eq!(ok_st, 101);

    ws_send_masked_text(&mut stream, "ping-m3a").await;
    let reply_raw = ws_read_server_text(&mut stream).await;
    let parsed: Value = serde_json::from_str(&reply_raw).unwrap();
    assert_eq!(parsed["room"], "lobby");
    assert_eq!(parsed["echo"], "ping-m3a");
    assert_eq!(parsed["has_ticket"], false);
    assert_eq!(parsed["mode"], "fast");
    assert_eq!(parsed["tenant"], "default");
    drop(stream);

    // Unloading plugin automatically removes its WS route -> returns 503 for authenticated caller.
    pm.toggle_plugin("ext.m3a.wsconfig", false, false)
        .await
        .unwrap();
    let (_, tkt2) = send_req(&app, "POST", "/api/v1/ws/ticket", Some(&sa_tok), None).await;
    let ticket2 = tkt2["ticket"].as_str().unwrap();
    let (after_st, _) = ws_handshake(
        addr,
        &format!("/api/v1/p/ext.m3a.wsconfig/ws/echo/lobby?ticket={ticket2}"),
    )
    .await;
    assert_eq!(after_st, 503);

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
