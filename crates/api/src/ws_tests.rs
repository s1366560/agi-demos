use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use agistack_contracts::{
    ClientWireCommand, ContentBlockDto, MessageSourceDto, ServerWireFrame, SessionEventDto,
    SessionEventPayloadDto, SessionSnapshotDto, TokenUsageDto,
};
use agistack_plugins::PluginManager;
use agistack_runtime::{EffectStack, EventEnvelope, HostKernel, PrincipalContext, RuntimeError};
use agistack_vault_auth::{TenantRole, TenantUserStore};
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as ClientMsg;
use tower::ServiceExt;

use crate::routes::build_router;
use crate::state::ApiState;
use crate::tests::NoopWasmJsExecutor;
use crate::ws::handle_socket_with_ping_interval;

fn sample_snapshot(session_id: &str, event_count: usize) -> SessionSnapshotDto {
    SessionSnapshotDto {
        plugin_projections: Default::default(),
        session_id: session_id.to_string(),
        event_count,
        active_surface_count: event_count,
        current_turn: 1,
        total_usage: TokenUsageDto::default(),
        tool_cards: Vec::new(),
        team_tasks: Vec::new(),
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: Vec::new(),
        last_turn_end_reason: Some("completed".into()),
    }
}

fn sample_event(seq: u64, text: &str) -> SessionEventDto {
    SessionEventDto {
        ignorable: false,
        seq,
        timestamp_ms: 1_000 + seq,
        event_type: "user_message".into(),
        text: Some(text.to_string()),
        payload: SessionEventPayloadDto::UserMessage {
            message_id: format!("m-{seq}"),
            content: vec![ContentBlockDto::Text {
                text: text.to_string(),
            }],
            source: MessageSourceDto::User,
        },
    }
}

fn make_api_state(profile: &str, require_auth: bool) -> (ApiState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("agistack-ws-test-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new(profile);
    let pm = PluginManager::new(profile, &dir, kernel.clone(), Arc::new(NoopWasmJsExecutor));
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new(profile, kernel, pm, identity)
        .with_require_auth(require_auth)
        .with_jwt_secret(b"ws-test-secret".to_vec());
    (state, dir)
}

async fn spawn_router(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

#[tokio::test]
async fn ws_ping_pong_after_seq_replay_malformed_json_and_unconditional_empty_sub_block() {
    let (state, dir) = make_api_state("desktop", false);
    let fx = EffectStack::new();

    // Register mock agent.command.* handlers on HostEventBus (zero agistack-core coupling!).
    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.authorize",
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    if sid == "s-valid" {
                        Ok(json!({ "session_id": sid, "tenant_id": "default" }))
                    } else {
                        Err(RuntimeError::Other(format!("unknown session '{sid}'")))
                    }
                })
            }),
            &fx,
        )
        .unwrap();

    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.session.events",
            Arc::new(|env| {
                Box::pin(async move {
                    let after = env.payload["after_seq"].as_u64().unwrap_or(0);
                    let all = vec![
                        sample_event(0, "e0"),
                        sample_event(1, "e1"),
                        sample_event(2, "e2"),
                        sample_event(3, "e3"),
                    ];
                    let filtered: Vec<_> = all.into_iter().filter(|e| e.seq > after).collect();
                    Ok(json!({ "session_id": "s-valid", "events": filtered }))
                })
            }),
            &fx,
        )
        .unwrap();

    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.snapshot",
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("s-valid");
                    let frame = ServerWireFrame::Projection {
                        session_id: sid.to_string(),
                        snapshot: sample_snapshot(sid, 4),
                    };
                    Ok(serde_json::to_value(frame).unwrap())
                })
            }),
            &fx,
        )
        .unwrap();

    let app = build_router(state.clone(), None);
    let (addr, server_handle) = spawn_router(app).await;

    let url = format!("ws://{addr}/api/v1/ws");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

    // 1. Unconditional empty `subscribed` disallow even when require_auth == false!
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "wire.session_event",
            "mock.agent",
            &PrincipalContext::local_desktop(),
            serde_json::to_value(ServerWireFrame::SessionEvent {
                session_id: "s-unsubscribed".into(),
                event: sample_event(0, "secret"),
            })
            .unwrap(),
        ))
        .await;
    let unexpected = tokio::time::timeout(Duration::from_millis(80), ws.next()).await;
    assert!(
        unexpected.is_err(),
        "empty subscribed set must NEVER receive wildcard session broadcasts"
    );

    // 2. RFC 6455 Ping -> Pong echo with exact payload!
    ws.send(ClientMsg::Ping(b"agistack-ping-check".to_vec()))
        .await
        .unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(pong, ClientMsg::Pong(b"agistack-ping-check".to_vec()));

    // 3. Malformed JSON & unknown command -> ServerWireFrame::Error without closing socket!
    ws.send(ClientMsg::Text("{not valid json".into()))
        .await
        .unwrap();
    let err1 = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ClientMsg::Text(err1_txt) = err1 else {
        panic!("expected text error frame");
    };
    let parsed_err1: ServerWireFrame = serde_json::from_str(&err1_txt).unwrap();
    assert!(matches!(parsed_err1, ServerWireFrame::Error { .. }));

    ws.send(ClientMsg::Text(
        r#"{"type":"unknown_cmd_xyz","foo":1}"#.into(),
    ))
    .await
    .unwrap();
    let err2 = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ClientMsg::Text(err2_txt) = err2 else {
        panic!("expected text error frame");
    };
    let parsed_err2: ServerWireFrame = serde_json::from_str(&err2_txt).unwrap();
    assert!(matches!(parsed_err2, ServerWireFrame::Error { .. }));

    // 4. Subscribe { session_id: "s-valid", after_seq: Some(1) } on SAME alive socket:
    // MUST deliver seq 2, seq 3 strictly BEFORE Projection!
    let sub_cmd = ClientWireCommand::Subscribe {
        session_id: "s-valid".into(),
        after_seq: Some(1),
    };
    ws.send(ClientMsg::Text(serde_json::to_string(&sub_cmd).unwrap()))
        .await
        .unwrap();

    let mut received = Vec::new();
    for _ in 0..3 {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let ClientMsg::Text(txt) = msg else {
            panic!("expected wire frame text");
        };
        received.push(serde_json::from_str::<ServerWireFrame>(&txt).unwrap());
    }
    match &received[0] {
        ServerWireFrame::SessionEvent { event, .. } => assert_eq!(event.seq, 2),
        other => panic!("expected seq 2 SessionEvent first, got {other:?}"),
    }
    match &received[1] {
        ServerWireFrame::SessionEvent { event, .. } => assert_eq!(event.seq, 3),
        other => panic!("expected seq 3 SessionEvent second, got {other:?}"),
    }
    assert!(matches!(received[2], ServerWireFrame::Projection { .. }));

    drop(ws);
    server_handle.abort();
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ws_pong_liveness_timeout_closes_dead_peer_and_disposes_subscription() {
    let (state, dir) = make_api_state("desktop", false);
    let fast_ws_router = Router::new()
        .route(
            "/fast-ws",
            get(
                |ws: WebSocketUpgrade, State(st): State<ApiState>| async move {
                    ws.on_upgrade(move |socket| {
                        handle_socket_with_ping_interval(
                            socket,
                            st,
                            PrincipalContext::local_desktop(),
                            None,
                            Duration::from_millis(35),
                        )
                    })
                    .into_response()
                },
            ),
        )
        .with_state(state.clone());

    let (addr, server_handle) = spawn_router(fast_ws_router).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/fast-ws"))
        .await
        .unwrap();

    // Wait briefly so the server registers its bus subscription.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(state.kernel.events().active_subscribers_summary().len(), 1);

    // Deliberately stall without polling `ws.next()` (so tungstenite does NOT auto-reply with Pong).
    // After WS_MAX_MISSED_PONGS (2) intervals (~120ms), the server MUST close the socket and
    // dispose its HostEventBus subscription cleanly!
    let mut disposed = false;
    for _ in 0..40 {
        if state
            .kernel
            .events()
            .active_subscribers_summary()
            .is_empty()
        {
            disposed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        disposed,
        "WS EventBus subscription must be disposed after pong timeout"
    );

    // Drain any buffered Ping frames from TCP buffer until server's Close/EOF arrives.
    let mut saw_close = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), ws.next()).await {
            Ok(Some(Ok(ClientMsg::Ping(_)))) => {}
            Ok(Some(Ok(ClientMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                saw_close = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        saw_close,
        "server must close unresponsive peer after missed pongs"
    );

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sse_events_stream_enforces_auth_rbac_tenant_isolation_redaction_and_drop_cleanup() {
    let (state, dir) = make_api_state("cloud", true);
    state.identity.ensure_tenant("alpha", "Alpha").unwrap();
    state.identity.ensure_tenant("beta", "Beta").unwrap();
    let (viewer_u, _) = state
        .identity
        .create_user("v@alpha.test", "V", "pass1234", "alpha", TenantRole::Viewer)
        .unwrap();
    let (owner_a, _) = state
        .identity
        .create_user("o@alpha.test", "OA", "pass1234", "alpha", TenantRole::Owner)
        .unwrap();
    let (owner_b, _) = state
        .identity
        .create_user("o@beta.test", "OB", "pass1234", "beta", TenantRole::Owner)
        .unwrap();

    let sign = |uid: &str, email: &str, tenant: &str, role: TenantRole| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        agistack_vault_auth::sign_session_token(
            &agistack_vault_auth::AuthClaims {
                session_id: format!("sess-{uid}"),
                user_id: uid.to_string(),
                email: email.to_string(),
                tenant_id: tenant.to_string(),
                role,
                issued_at_secs: now,
                expires_at_secs: now + 3600,
            },
            &state.jwt_secret,
        )
        .unwrap()
    };
    let viewer_tok = sign(&viewer_u.id, &viewer_u.email, "alpha", TenantRole::Viewer);
    let owner_a_tok = sign(&owner_a.id, &owner_a.email, "alpha", TenantRole::Owner);
    let _owner_b_tok = sign(&owner_b.id, &owner_b.email, "beta", TenantRole::Owner);

    let app = build_router(state.clone(), None);

    // 1. Unauthenticated -> 401.
    let r_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/stream?topics=demo.*")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Invalid ticket -> 401.
    let r_bad_ticket = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/stream?topics=demo.*&ticket=bogus")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_bad_ticket.status(), StatusCode::UNAUTHORIZED);

    // 3. Viewer lacks HOST_PERM_EVENTS_INSPECT -> 403.
    let r_viewer = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/events/stream?topics=demo.*")
                .header(header::AUTHORIZATION, format!("Bearer {viewer_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_viewer.status(), StatusCode::FORBIDDEN);

    // 4. Owner A connects via one-time ticket, gets 200 text/event-stream, receives ONLY alpha
    // events (with secrets redacted & prompt_tokens preserved), and zero leaked subscriptions on drop!
    let ticket_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/ws/ticket")
                .header(header::AUTHORIZATION, format!("Bearer {owner_a_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ticket_resp.status(), StatusCode::OK);
    let ticket_val: Value = serde_json::from_slice(
        &axum::body::to_bytes(ticket_resp.into_body(), 16 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let ticket = ticket_val["ticket"].as_str().unwrap();

    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/events/stream?topics=demo.*,demo.a&ticket={ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(state.kernel.events().active_subscribers_summary().len(), 1);

    // Replaying the same ticket MUST return 401!
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/events/stream?topics=demo.*&ticket={ticket}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    let mut body_stream = sse_resp.into_body().into_data_stream();
    // Immediate `:connected` comment frame flushes headers immediately.
    let first_chunk = tokio::time::timeout(Duration::from_secs(1), body_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&first_chunk).contains("connected"));

    // Publish tenant beta event (MUST NOT be delivered) and tenant alpha event (MUST be delivered ONCE
    // despite overlapping patterns `demo.*,demo.a`, with api_key redacted & prompt_tokens preserved!).
    let mut beta_p = PrincipalContext::anonymous("beta");
    beta_p.tenant_id = "beta".into();
    beta_p.auth_method = "jwt".into();
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "demo.a",
            "test",
            &beta_p,
            json!({ "secret_tenant": "beta-only" }),
        ))
        .await;

    let mut alpha_p = PrincipalContext::anonymous("alpha");
    alpha_p.tenant_id = "alpha".into();
    alpha_p.auth_method = "jwt".into();
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "demo.a",
            "test",
            &alpha_p,
            json!({
                "api_key": "sk-top-secret",
                "prompt_tokens": 420,
                "msg": "alpha-ok"
            }),
        ))
        .await;

    let ev_chunk = tokio::time::timeout(Duration::from_secs(1), body_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ev_text = String::from_utf8_lossy(&ev_chunk);
    assert!(ev_text.contains("alpha-ok"), "got: {ev_text}");
    assert!(ev_text.contains("[REDACTED]"), "got: {ev_text}");
    assert!(!ev_text.contains("sk-top-secret"), "got: {ev_text}");
    assert!(!ev_text.contains("beta-only"), "got: {ev_text}");
    assert!(
        ev_text.contains("420"),
        "prompt_tokens must be preserved: {ev_text}"
    );

    // The subscriber cannot infer lost events from sequence numbers after tenant filtering.
    // Force a reconnect and a fresh UI baseline instead of continuing a partial stream.
    for _ in 0..257 {
        state
            .kernel
            .events()
            .publish(EventEnvelope::new("demo.a", "test", &alpha_p, json!({})))
            .await;
    }
    assert!(body_stream.next().await.is_none());

    // Dropping the SSE stream immediately unsubscribes via EffectStack::dispose_sync()!
    drop(body_stream);
    assert_eq!(
        state.kernel.events().active_subscribers_summary().len(),
        0,
        "SSE drop must synchronously dispose HostEventBus subscription"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn plugin_asset_client_module_rev_caching_and_sandbox_iframe_csp() {
    let (state, dir) = make_api_state("desktop", false);
    // Schema settings require an authenticated desktop instance.
    let ipc = uuid::Uuid::new_v4().to_string();
    let state = state.with_ipc_secret(&ipc);
    let desktop_request = || Request::builder().header("x-agistack-ipc-secret", &ipc);
    let pkg_dir = dir.join("ext-esm-pkg");
    std::fs::create_dir_all(pkg_dir.join("ui")).unwrap();
    let esm_body = b"export default function View() { return null; }\n";
    let html_body = b"<!doctype html><html><body>sandbox</body></html>";
    std::fs::write(pkg_dir.join("ui/panel.mjs"), esm_body).unwrap();
    std::fs::write(pkg_dir.join("ui/index.html"), html_body).unwrap();
    std::fs::write(
        pkg_dir.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": "2.0",
            "id": "ext.esm.demo",
            "name": "External ESM Demo",
            "version": "1.0.0",
            "runtime": { "kind": "declarative" },
            "permissions": { "required": ["ui:client_module"] },
            "settings": { "category": "extensions", "schema": { "type": "object", "properties": {} } },
            "ui": {
                "views": [
                    {
                        "id": "mod",
                        "title": "ESM View",
                        "chrome": "fullscreen",
                        "renderer": "client_module",
                        "entry": "ui/panel.mjs"
                    },
                    {
                        "id": "frame",
                        "title": "Iframe View",
                        "renderer": "sandbox_iframe",
                        "entry": "ui/index.html"
                    }
                ]
            },
            "assets": { "ui_dir": "ui" }
        }))
        .unwrap(),
    )
    .unwrap();

    let task = state
        .plugin_manager
        .enqueue_install(agistack_plugins::PluginInstallRequest {
            spec: pkg_dir.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    // Wait for FIFO install worker to finish.
    for _ in 0..100 {
        if let Some(snap) = state.plugin_manager.tasks().get(&task.id) {
            if snap.status == agistack_plugins::PluginTaskStatus::Done {
                break;
            }
            assert_ne!(
                snap.status,
                agistack_plugins::PluginTaskStatus::Failed,
                "install failed: {:?}",
                snap.error
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let app = build_router(state.clone(), None);

    // 1. UI assembly exposes chrome, category, and rev-hashed module_url for granted client_module.
    let assembly_resp = app
        .clone()
        .oneshot(
            desktop_request()
                .uri("/api/v1/ui/assembly")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(assembly_resp.status(), StatusCode::OK);
    let assembly_val: Value = serde_json::from_slice(
        &axum::body::to_bytes(assembly_resp.into_body(), 128 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let views = assembly_val["views"].as_array().unwrap();
    let mod_view = views
        .iter()
        .find(|v| v["full_view_id"] == "ext.esm.demo:mod")
        .unwrap();
    assert_eq!(mod_view["view"]["chrome"], "fullscreen");
    let module_url = mod_view["module_url"].as_str().unwrap();
    assert!(module_url.starts_with("/api/v1/plugins/ext.esm.demo/assets/ui/panel.mjs?rev="));

    assert_eq!(assembly_val["host_access"]["can_inspect_plugins"], true);
    let sections = assembly_val["settings_sections"].as_array().unwrap();
    let sec = sections
        .iter()
        .find(|s| s["plugin_id"] == "ext.esm.demo")
        .unwrap();
    assert_eq!(sec["category"], "extensions");

    // 2. Fetching client_module with matching ?rev=<sha256> returns JS + immutable cache + nosniff.
    let esm_ok = app
        .clone()
        .oneshot(
            desktop_request()
                .uri(module_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(esm_ok.status(), StatusCode::OK);
    assert_eq!(
        esm_ok.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/javascript; charset=utf-8"
    );
    assert_eq!(
        esm_ok
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    assert_eq!(
        esm_ok.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=31536000, immutable"
    );
    assert!(esm_ok
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .is_none());

    // 3. Mismatched ?rev= falls back to Cache-Control: no-store.
    let esm_bad_rev = app
        .clone()
        .oneshot(
            desktop_request()
                .uri("/api/v1/plugins/ext.esm.demo/assets/ui/panel.mjs?rev=deadbeef")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(esm_bad_rev.status(), StatusCode::OK);
    assert_eq!(
        esm_bad_rev.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );

    // 4. Sandbox iframe HTML ALWAYS keeps strict sandbox CSP + nosniff + no-store.
    let html_resp = app
        .clone()
        .oneshot(
            desktop_request()
                .uri("/api/v1/plugins/ext.esm.demo/assets/ui/index.html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    assert!(html_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("sandbox allow-scripts"));
    assert_eq!(
        html_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );

    // 5. Revoking ui:client_module fails closed: module_url disappears and panel.mjs gets sandbox CSP!
    state
        .kernel
        .permissions()
        .set_plugin_grants("ext.esm.demo", Vec::<String>::new());
    let assembly_after = state.plugin_manager.ui_assembly().await;
    let mod_after = assembly_after
        .views
        .iter()
        .find(|v| v.full_view_id == "ext.esm.demo:mod")
        .unwrap();
    assert!(mod_after.module_url.is_none());
    let esm_revoked = app
        .clone()
        .oneshot(
            desktop_request()
                .uri(module_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(esm_revoked.status(), StatusCode::OK);
    assert!(esm_revoked
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("sandbox allow-scripts"));
    assert_eq!(
        esm_revoked.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[path = "principal_tests.rs"]
mod principal_tests;

#[path = "client_assets_tests.rs"]
mod client_assets_tests;
