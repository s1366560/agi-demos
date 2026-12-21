use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_contracts::{
    ClientWireCommand, ContentBlockDto, MessageSourceDto, ServerWireFrame, SessionEventDto,
    SessionEventPayloadDto, SessionSnapshotDto, TokenUsageDto,
};
use agistack_plugins::PluginManager;
use agistack_runtime::{EffectStack, EventEnvelope, HostKernel, PrincipalContext};
use agistack_vault_auth::TenantUserStore;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message as ClientMsg;

use crate::routes::build_router;
use crate::state::ApiState;
use crate::tests::NoopWasmJsExecutor;
use crate::ws::{handle_socket_with_ping_interval, MAX_SUB_BUFFER_FRAMES};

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

fn make_api_state() -> (ApiState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("agistack-ws-i2-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(NoopWasmJsExecutor),
    );
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let state = ApiState::new("desktop", kernel, pm, identity)
        .with_require_auth(false)
        .with_jwt_secret(b"ws-i2-test-secret".to_vec());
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

async fn recv_wire_frame<S>(ws: &mut S) -> ServerWireFrame
where
    S: StreamExt<Item = Result<ClientMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await.expect("ws stream ended").unwrap() {
                ClientMsg::Text(text) => {
                    return serde_json::from_str::<ServerWireFrame>(&text).unwrap();
                }
                ClientMsg::Ping(_) | ClientMsg::Pong(_) => continue,
                other => panic!("unexpected ws message: {other:?}"),
            }
        }
    })
    .await
    .expect("timed out waiting for wire frame")
}

#[tokio::test]
async fn ws_rejects_traversal_and_oversized_session_ids_before_event_bus_dispatch() {
    let (state, dir) = make_api_state();
    let fx = EffectStack::new();
    let auth_calls = Arc::new(AtomicUsize::new(0));
    let auth_calls_cb = Arc::clone(&auth_calls);

    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.authorize",
            Arc::new(move |env| {
                let calls = Arc::clone(&auth_calls_cb);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "tenant_id": "default" }))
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
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(serde_json::to_value(ServerWireFrame::Projection {
                        session_id: sid.to_string(),
                        snapshot: sample_snapshot(sid, 0),
                    })
                    .unwrap())
                })
            }),
            &fx,
        )
        .unwrap();

    let (addr, server) = spawn_router(build_router(state, None)).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();

    let oversized_129 = "a".repeat(129);
    let oversized_128k = "x".repeat(131_072);
    let invalid_ids: Vec<&str> = vec![
        "",
        "../etc",
        "a/b",
        "a\\b",
        "foo..bar",
        "bad id",
        "bad\tid",
        "bad\nid",
        "tenant:alpha",
        "TENANT:ALPHA",
        &oversized_129,
        &oversized_128k,
    ];

    for bad_id in &invalid_ids {
        for cmd in [
            ClientWireCommand::Subscribe {
                session_id: (*bad_id).to_string(),
                after_seq: None,
            },
            ClientWireCommand::SendMessage {
                operation_id: None,
                session_id: (*bad_id).to_string(),
                message: "hello".into(),
                preset_id: None,
                attachment_ids: vec![],
            },
        ] {
            ws.send(ClientMsg::Text(serde_json::to_string(&cmd).unwrap()))
                .await
                .unwrap();
            let frame = recv_wire_frame(&mut ws).await;
            match frame {
                ServerWireFrame::Error { message, .. } => {
                    assert!(
                        message.len() < 256,
                        "error must not echo oversized session_id: len={}",
                        message.len()
                    );
                }
                other => panic!("expected Error for bad session_id, got {other:?}"),
            }
        }
    }

    assert_eq!(
        auth_calls.load(Ordering::SeqCst),
        0,
        "invalid session_ids must be rejected before any EventBus/DB dispatch"
    );

    // Valid session_id still works on the same open socket.
    let valid_cmd = ClientWireCommand::Subscribe {
        session_id: "sess-valid_123".into(),
        after_seq: None,
    };
    ws.send(ClientMsg::Text(serde_json::to_string(&valid_cmd).unwrap()))
        .await
        .unwrap();
    match recv_wire_frame(&mut ws).await {
        ServerWireFrame::Projection { session_id, .. } => assert_eq!(session_id, "sess-valid_123"),
        other => panic!("expected Projection for valid session_id, got {other:?}"),
    }
    assert_eq!(auth_calls.load(Ordering::SeqCst), 1);

    let _ = ws.close(None).await;
    server.abort();
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ws_level_triggered_close_latch_breaks_out_when_pong_times_out_during_inflight_command() {
    let (state, dir) = make_api_state();
    let fx = EffectStack::new();
    let auth_started = Arc::new(Notify::new());
    let auth_release = Arc::new(Notify::new());
    let started_cb = Arc::clone(&auth_started);
    let release_cb = Arc::clone(&auth_release);

    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.authorize",
            Arc::new(move |env| {
                let s = Arc::clone(&started_cb);
                let r = Arc::clone(&release_cb);
                Box::pin(async move {
                    s.notify_one();
                    r.notified().await;
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "tenant_id": "default" }))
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
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(serde_json::to_value(ServerWireFrame::Projection {
                        session_id: sid.to_string(),
                        snapshot: sample_snapshot(sid, 0),
                    })
                    .unwrap())
                })
            }),
            &fx,
        )
        .unwrap();

    async fn fast_ping_ws(
        ws: WebSocketUpgrade,
        State(state): State<ApiState>,
    ) -> impl IntoResponse {
        ws.on_upgrade(move |socket| {
            handle_socket_with_ping_interval(
                socket,
                state,
                PrincipalContext::local_desktop(),
                None,
                Duration::from_millis(25),
            )
        })
    }

    let app = Router::new()
        .route("/ws-fast", get(fast_ping_ws))
        .with_state(state.clone());
    let (addr, server) = spawn_router(app).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws-fast"))
        .await
        .unwrap();

    // Send Subscribe so main loop is stuck awaiting `agent.command.authorize` while
    // `writer_task` hits Pong timeout and sets the watch close latch.
    let sub = ClientWireCommand::Subscribe {
        session_id: "sess-inflight".into(),
        after_seq: None,
    };
    ws.send(ClientMsg::Text(serde_json::to_string(&sub).unwrap()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), auth_started.notified())
        .await
        .expect("authorize handler should start");

    // Wait long enough for WS_MAX_MISSED_PONGS (2 * 25ms + buffer) without reading or sending Pong.
    tokio::time::sleep(Duration::from_millis(160)).await;

    // Now release the in-flight RPC; keep client TCP socket open (half-open peer).
    auth_release.notify_one();

    // Main loop MUST observe the level-triggered watch latch immediately and dispose HostEventBus sub.
    let mut disposed = false;
    let principal = PrincipalContext::local_desktop();
    for _ in 0..40 {
        let delivered = state
            .kernel
            .events()
            .publish(EventEnvelope::new(
                "wire.session_event",
                "test",
                &principal,
                json!({}),
            ))
            .await;
        if delivered == 0 {
            disposed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        disposed,
        "HostEventBus subscription must dispose cleanly when Pong times out during in-flight RPC"
    );

    drop(ws);
    server.abort();
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ws_buffering_to_live_preserves_order_and_gates_resync_task_until_live() {
    let (state, dir) = make_api_state();
    let fx = EffectStack::new();
    let snap_entered = Arc::new(Notify::new());
    let snap_release = Arc::new(Notify::new());
    let snap_calls = Arc::new(AtomicUsize::new(0));

    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.authorize",
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "tenant_id": "default" }))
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
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({
                        "session_id": sid,
                        "events": [sample_event(1, "r1"), sample_event(2, "r2")]
                    }))
                })
            }),
            &fx,
        )
        .unwrap();

    let entered_cb = Arc::clone(&snap_entered);
    let release_cb = Arc::clone(&snap_release);
    let calls_cb = Arc::clone(&snap_calls);
    state
        .kernel
        .events()
        .handle(
            "mock.agent",
            "agent.command.snapshot",
            Arc::new(move |env| {
                let entered = Arc::clone(&entered_cb);
                let release = Arc::clone(&release_cb);
                let calls = Arc::clone(&calls_cb);
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("").to_string();
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 || n == 2 {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let count = if sid == "s-overflow" && n > 2 {
                        2_000
                    } else {
                        2
                    };
                    Ok(serde_json::to_value(ServerWireFrame::Projection {
                        session_id: sid.clone(),
                        snapshot: sample_snapshot(&sid, count),
                    })
                    .unwrap())
                })
            }),
            &fx,
        )
        .unwrap();

    let (addr, server) = spawn_router(build_router(state.clone(), None)).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v1/ws"))
        .await
        .unwrap();
    let principal = PrincipalContext::local_desktop();

    // Case 1: Concurrent live frames during Buffering flush strictly after Projection in ascending order.
    let sub1 = ClientWireCommand::Subscribe {
        session_id: "s-order".into(),
        after_seq: Some(0),
    };
    ws.send(ClientMsg::Text(serde_json::to_string(&sub1).unwrap()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), snap_entered.notified())
        .await
        .unwrap();

    // Publish duplicate seq=2 plus new live seq=3,4,5 while still in SubState::Buffering.
    for seq in [2u64, 3, 4, 5] {
        let frame = ServerWireFrame::SessionEvent {
            session_id: "s-order".into(),
            event: sample_event(seq, &format!("live-{seq}")),
        };
        state
            .kernel
            .events()
            .publish(EventEnvelope::new(
                "wire.session_event",
                "test",
                &principal,
                serde_json::to_value(&frame).unwrap(),
            ))
            .await;
    }
    snap_release.notify_one();

    // Read through the end of the buffered frames before publishing delayed events.
    let mut received = Vec::new();
    for _ in 0..6 {
        received.push(recv_wire_frame(&mut ws).await);
    }
    let summary: Vec<String> = received
        .iter()
        .map(|f| match f {
            ServerWireFrame::SessionEvent { event, .. } => format!("ev:{}", event.seq),
            ServerWireFrame::Projection { snapshot, .. } => {
                format!("proj:{}", snapshot.event_count)
            }
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        summary,
        vec!["ev:1", "ev:2", "proj:2", "ev:3", "ev:4", "ev:5"],
        "Buffering->Live flush must deduplicate seq<=2 and preserve strict ascending order"
    );

    // The asynchronous wire pump can deliver a journal event *after*
    // snapshot and buffered flush. It was already emitted by the replay.
    for seq in [1u64, 2, 6] {
        let frame = ServerWireFrame::SessionEvent {
            session_id: "s-order".into(),
            event: sample_event(seq, &format!("late-{seq}")),
        };
        state
            .kernel
            .events()
            .publish(EventEnvelope::new(
                "wire.session_event",
                "test",
                &principal,
                serde_json::to_value(&frame).unwrap(),
            ))
            .await;
    }
    let live = recv_wire_frame(&mut ws).await;
    assert!(
        matches!(&live, ServerWireFrame::SessionEvent { event, .. } if event.seq == 6),
        "replayed event appeared again after cutover: {live:?}"
    );

    // Case 2: Overflowing SubState::Buffering MUST NOT invoke resync_task mid-replay;
    // resync Projection fires strictly AFTER Buffering -> Live transition.
    let sub2 = ClientWireCommand::Subscribe {
        session_id: "s-overflow".into(),
        after_seq: Some(0),
    };
    ws.send(ClientMsg::Text(serde_json::to_string(&sub2).unwrap()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), snap_entered.notified())
        .await
        .unwrap();
    assert_eq!(snap_calls.load(Ordering::SeqCst), 2);

    // Flood MAX_SUB_BUFFER_FRAMES + 10 frames while `s-overflow` is still Buffering.
    for i in 0..(MAX_SUB_BUFFER_FRAMES as u64 + 10) {
        let frame = ServerWireFrame::SessionEvent {
            session_id: "s-overflow".into(),
            event: sample_event(10 + i, "flood"),
        };
        state
            .kernel
            .events()
            .publish(EventEnvelope::new(
                "wire.session_event",
                "test",
                &principal,
                serde_json::to_value(&frame).unwrap(),
            ))
            .await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        snap_calls.load(Ordering::SeqCst),
        2,
        "resync_task must NOT call snapshot while session is still in SubState::Buffering"
    );

    snap_release.notify_one();

    // First 3 frames for s-overflow MUST be ev:1, ev:2, proj:2 (no mid-replay resync interleaving),
    // followed later by the resync Projection(2000) once transitioned to Live.
    let f1 = recv_wire_frame(&mut ws).await;
    let f2 = recv_wire_frame(&mut ws).await;
    let f3 = recv_wire_frame(&mut ws).await;
    assert!(matches!(f1, ServerWireFrame::SessionEvent { ref event, .. } if event.seq == 1));
    assert!(matches!(f2, ServerWireFrame::SessionEvent { ref event, .. } if event.seq == 2));
    assert!(
        matches!(f3, ServerWireFrame::Projection { ref snapshot, .. } if snapshot.event_count == 2)
    );

    let mut saw_resync_proj = false;
    for _ in 0..1200 {
        if let ServerWireFrame::Projection {
            session_id,
            snapshot,
        } = recv_wire_frame(&mut ws).await
        {
            if session_id == "s-overflow" && snapshot.event_count == 2_000 {
                saw_resync_proj = true;
                break;
            }
        }
    }
    assert!(
        saw_resync_proj,
        "overflowed Buffering session must receive resync Projection after transitioning to Live"
    );

    let _ = ws.close(None).await;
    server.abort();
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ws_error_frames_route_strictly_to_subscribed_session_and_drop_unscoped_bus_errors() {
    let (state, dir) = make_api_state();
    let fx = EffectStack::new();

    state
        .kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            "agent.command.authorize",
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "tenant_id": env.tenant_id }))
                })
            }),
            &fx,
        )
        .unwrap();

    state
        .kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            "agent.command.snapshot",
            Arc::new(|env| {
                Box::pin(async move {
                    let sid = env.payload["session_id"]
                        .as_str()
                        .unwrap_or("s")
                        .to_string();
                    Ok(serde_json::to_value(ServerWireFrame::Projection {
                        session_id: sid.clone(),
                        snapshot: sample_snapshot(&sid, 0),
                    })
                    .unwrap())
                })
            }),
            &fx,
        )
        .unwrap();

    let app = build_router(state.clone(), None);
    let (addr, server) = spawn_router(app).await;
    let ws_url = format!("ws://{addr}/api/v1/ws");

    let (mut ws_a, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut ws_b, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut ws_idle, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // Subscribe ws_a -> sess-a, ws_b -> sess-b, leave ws_idle unsubscribed.
    ws_a.send(ClientMsg::Text(
        serde_json::to_string(&ClientWireCommand::Subscribe {
            session_id: "sess-a".into(),
            after_seq: None,
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    assert!(matches!(
        recv_wire_frame(&mut ws_a).await,
        ServerWireFrame::Projection { ref session_id, .. } if session_id == "sess-a"
    ));

    ws_b.send(ClientMsg::Text(
        serde_json::to_string(&ClientWireCommand::Subscribe {
            session_id: "sess-b".into(),
            after_seq: None,
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    assert!(matches!(
        recv_wire_frame(&mut ws_b).await,
        ServerWireFrame::Projection { ref session_id, .. } if session_id == "sess-b"
    ));

    let mut principal = PrincipalContext::local_desktop();
    principal.tenant_id = "default".into();

    // Case 1: Session-scoped Error on wire.error routes ONLY to ws_a.
    let err_a = ServerWireFrame::Error {
        session_id: Some("sess-a".into()),
        operation_id: Some("op-1".into()),
        failure: None,
        message: "turn failed on a".into(),
    };
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "wire.error",
            "agistack.agent-runtime",
            &principal,
            serde_json::to_value(&err_a).unwrap(),
        ))
        .await;

    let got_a = recv_wire_frame(&mut ws_a).await;
    assert!(
        matches!(
            &got_a,
            ServerWireFrame::Error {
                session_id: Some(sid),
                message,
                ..
            } if sid == "sess-a" && message == "turn failed on a"
        ),
        "ws_a expected scoped error, got: {got_a:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(120), ws_b.next())
            .await
            .is_err(),
        "ws_b must NOT receive session-a error"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(120), ws_idle.next())
            .await
            .is_err(),
        "unsubscribed ws_idle must NOT receive session-a error"
    );

    // Case 2: Unscoped Error (session_id: None) on wire.error is dropped for ALL clients.
    let err_unscoped = ServerWireFrame::Error {
        session_id: None,
        operation_id: None,
        failure: None,
        message: "unscoped leak".into(),
    };
    state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "wire.error",
            "demo.rogue",
            &principal,
            serde_json::to_value(&err_unscoped).unwrap(),
        ))
        .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(120), ws_a.next())
            .await
            .is_err(),
        "ws_a must NOT receive unscoped bus error"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(120), ws_b.next())
            .await
            .is_err(),
        "ws_b must NOT receive unscoped bus error"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(120), ws_idle.next())
            .await
            .is_err(),
        "ws_idle must NOT receive unscoped bus error"
    );

    // Case 3: Connection-local errors via WsConnCtx::send_error STILL work for ws_idle only.
    ws_idle
        .send(ClientMsg::Text("{not-valid-json".into()))
        .await
        .unwrap();
    let local_err = recv_wire_frame(&mut ws_idle).await;
    assert!(matches!(
        local_err,
        ServerWireFrame::Error {
            session_id: None,
            ..
        }
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), ws_a.next())
            .await
            .is_err(),
        "ws_a must NOT receive ws_idle local error"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), ws_b.next())
            .await
            .is_err(),
        "ws_b must NOT receive ws_idle local error"
    );

    let _ = ws_a.close(None).await;
    let _ = ws_b.close(None).await;
    let _ = ws_idle.close(None).await;
    server.abort();
    fx.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
