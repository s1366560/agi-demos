//! WS bridge, deterministic restart control, server eviction, client watchdog, and 401 halt
//! P0 tests for `agistack.cloud-edge` (`F1.4a`, `F1.4b`).

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_cloud_edge_contracts::{DeviceKind, DeviceTunnelFrame, ExecutionTarget};
use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_contracts::{
    ClientWireCommand, ContentBlockDto, ServerWireFrame, SessionEventDto, SessionEventPayloadDto,
    SessionSnapshotDto, StreamFrameDto, TokenUsageDto,
};
use agistack_harness::event_contracts::{
    TOPIC_WIRE_ERROR, TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_net_guard::NetGuardPolicy;
use agistack_plugin_sdk::native::{PluginManifestV2, ZeroPrivilegePlugin};
use agistack_runtime::{
    ws_channel_pair, HostKernel, PluginWsSession, PrincipalContext, WsFrame, WsSink, WsStream,
};
use async_trait::async_trait;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::{mpsc, Mutex};

use super::*;
use crate::device_registry::DeviceRegistry;
use crate::task_dispatcher::TaskDispatcher;
use crate::tunnel_server::handle_device_tunnel;

fn loopback_test_policy() -> NetGuardPolicy {
    NetGuardPolicy::unrestricted()
        .with_follow_redirects(false)
        .with_allow_system_proxy(false)
}

#[derive(Default)]
struct CaptureHost(std::sync::OnceLock<ScopedHostApi>);

#[async_trait]
impl ZeroPrivilegePlugin for CaptureHost {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.get_or_init(|| host.clone());
        Ok(())
    }
}

#[tokio::test]
async fn cloud_turn_ws_bridge_streams_canonical_wire_frames_and_persists_receipt() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    for topic in [
        TOPIC_WIRE_STREAM_FRAME,
        TOPIC_WIRE_SESSION_EVENT,
        TOPIC_WIRE_PROJECTION,
        TOPIC_WIRE_ERROR,
    ] {
        let tx = ev_tx.clone();
        kernel.events().subscribe(
            "test.wire.observer",
            topic,
            "*",
            Arc::new(move |env| {
                let tx = tx.clone();
                Box::pin(async move {
                    let _ = tx.send((env.topic, env.payload));
                })
            }),
            kernel.context().effects(),
        );
    }

    let ws_app = Router::new()
        .route(
            "/api/v1/ws/ticket",
            post(|| async { Json(json!({ "ticket": "tkt-bridge-1" })) }),
        )
        .route(
            "/api/v1/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    let mut created_sessions: HashSet<String> = HashSet::new();
                    while let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await {
                        if let Ok(cmd) = serde_json::from_str::<ClientWireCommand>(&txt) {
                            match cmd {
                                ClientWireCommand::Subscribe { session_id, .. } => {
                                    if !created_sessions.contains(&session_id) {
                                        let err = ServerWireFrame::Error {
                                            session_id: Some(session_id),
                                            operation_id: None,
                                            failure: Some(FailureInfo::new(
                                                FailureDomain::Permission,
                                                "SESSION_UNAVAILABLE",
                                            )),
                                            message: "session unavailable or permission denied"
                                                .into(),
                                        };
                                        let s = serde_json::to_string(&err).unwrap();
                                        let _ = socket.send(AxumWsMsg::Text(s.into())).await;
                                    }
                                }
                                ClientWireCommand::SendMessage {
                                    session_id: target_sid,
                                    ..
                                } => {
                                    created_sessions.insert(target_sid.clone());
                                    // Sleep longer than the 150ms post-terminal drain window so a
                                    // premature Subscribe error would kill this turn.
                                    tokio::time::sleep(Duration::from_millis(200)).await;
                                    let frames = [
                                        ServerWireFrame::StreamFrame {
                                            session_id: target_sid.clone(),
                                            frame: StreamFrameDto::TextDelta {
                                                turn: 1,
                                                step: 1,
                                                text: "Hello ".into(),
                                            },
                                        },
                                        ServerWireFrame::StreamFrame {
                                            session_id: target_sid.clone(),
                                            frame: StreamFrameDto::TextDelta {
                                                turn: 1,
                                                step: 1,
                                                text: "from cloud!".into(),
                                            },
                                        },
                                        ServerWireFrame::SessionEvent {
                                            session_id: target_sid.clone(),
                                            event: SessionEventDto {
                                                ignorable: false,
                                                seq: 1,
                                                timestamp_ms: 100,
                                                event_type: "assistant_message".into(),
                                                text: Some("Hello from cloud!".into()),
                                                payload: SessionEventPayloadDto::AssistantMessage {
                                                    turn: 1,
                                                    step: 1,
                                                    content: vec![ContentBlockDto::Text {
                                                        text: "Hello from cloud!".into(),
                                                    }],
                                                    tool_calls: vec![],
                                                    stream: vec![],
                                                    usage: None,
                                                    interrupted: false,
                                                },
                                            },
                                        },
                                        ServerWireFrame::SessionEvent {
                                            session_id: target_sid.clone(),
                                            event: SessionEventDto {
                                                ignorable: false,
                                                seq: 2,
                                                timestamp_ms: 101,
                                                event_type: "turn_end".into(),
                                                text: None,
                                                payload: SessionEventPayloadDto::TurnEnd {
                                                    turn: 1,
                                                    reason: "completed".into(),
                                                },
                                            },
                                        },
                                        ServerWireFrame::Projection {
                                            session_id: target_sid.clone(),
                                            snapshot: SessionSnapshotDto {
                                                plugin_projections: Default::default(),
                                                session_id: target_sid.clone(),
                                                event_count: 2,
                                                active_surface_count: 1,
                                                current_turn: 1,
                                                total_usage: TokenUsageDto::default(),
                                                tool_cards: vec![],
                                                team_tasks: vec![],
                                                pending_inbox_next_turn: 0,
                                                pending_inbox_next_step: 0,
                                                pending_hitl_calls: vec![],
                                                last_turn_end_reason: Some("completed".into()),
                                            },
                                        },
                                    ];
                                    for f in frames {
                                        let s = serde_json::to_string(&f).unwrap();
                                        let _ = socket.send(AxumWsMsg::Text(s.into())).await;
                                    }
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                })
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, ws_app).await;
    });

    let client = CloudEdgeClient::new(host, "desktop".into()).unwrap();
    client.set_test_net_policy(Some(loopback_test_policy()));
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: format!("http://{addr}"),
        token: "as_dev_test".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "scope-1".into(),
        user_email: Some("alice@example.com".into()),
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    });

    let accepted = client
        .proxy_turn_to_cloud(
            &PrincipalContext::local_desktop(),
            "local-sess-42",
            &ExecutionTarget::Cloud,
            RemoteTurn::Dispatch {
                message: "hello cloud",
                preset_id: None,
                operation_id: Some("op-stream-1"),
            },
        )
        .await
        .unwrap();
    assert_eq!(accepted["reason"], "accepted");
    assert_eq!(accepted["session_id"], "local-sess-42");
    assert_eq!(accepted["operation_id"], "op-stream-1");

    let mut received_frames = Vec::new();
    for _ in 0..5 {
        let (topic, payload) = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .expect("must receive canonical wire frame")
            .expect("channel open");
        let parsed: ServerWireFrame = serde_json::from_value(payload)
            .expect("payload must strictly deserialize as ServerWireFrame");
        received_frames.push((topic, parsed));
    }

    assert!(received_frames.iter().any(|(t, f)| {
        t == TOPIC_WIRE_STREAM_FRAME
            && matches!(
                f,
                ServerWireFrame::StreamFrame {
                    session_id,
                    frame: StreamFrameDto::TextDelta { text, .. }
                } if session_id == "local-sess-42" && text == "Hello "
            )
    }));
    assert!(received_frames.iter().any(|(t, f)| {
        t == TOPIC_WIRE_PROJECTION
            && matches!(
                f,
                ServerWireFrame::Projection {
                    session_id,
                    snapshot
                } if session_id == "local-sess-42" && snapshot.session_id == "local-sess-42"
            )
    }));

    assert!(
        !received_frames
            .iter()
            .any(|(t, f)| t == TOPIC_WIRE_ERROR || matches!(f, ServerWireFrame::Error { .. })),
        "brand-new cloud session must never emit a spurious SESSION_UNAVAILABLE error frame"
    );

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        client.active_ws_bridges.read().unwrap().is_empty(),
        "completed WS bridge task must be cleaned up from active_ws_bridges"
    );
    let task_id = accepted["task"]["task_id"].as_str().unwrap();
    let queried = client
        .proxy_turn_to_cloud(
            &PrincipalContext::local_desktop(),
            "local-sess-42",
            &ExecutionTarget::Cloud,
            RemoteTurn::Query {
                operation_id: "op-stream-1",
                task_id,
                include_final_text: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(queried["reason"], "completed");
    assert_eq!(queried["final_text"], "Hello from cloud!");
    kernel.dispose().await;
}

#[tokio::test]
async fn proxy_control_derives_deterministic_remote_session_id_after_restart() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_paths);
    let app = Router::new().route(
        "/api/v1/p/agistack.agent-runtime/sessions/{sid}/steer",
        post(
            move |axum::extract::Path(sid): axum::extract::Path<String>| {
                let seen = Arc::clone(&seen_clone);
                async move {
                    seen.lock().await.push(sid);
                    Json(json!({ "ok": true }))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = CloudEdgeClient::new(host, "desktop".into()).unwrap();
    client.set_test_net_policy(Some(loopback_test_policy()));
    let binding = CloudBinding {
        cloud_url: format!("http://{addr}"),
        token: "as_dev_test".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "scope-restart".into(),
        user_email: None,
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    };
    let expected_remote =
        crate::cloud_client::proxy::deterministic_remote_session_id(&binding, "s-restart");
    *client.binding.write().unwrap() = Some(binding);
    client.paired_cloud_sessions.write().unwrap().clear();

    let res = client
        .proxy_control_to_cloud(
            &PrincipalContext::local_desktop(),
            "s-restart",
            &ExecutionTarget::Cloud,
            "steer",
            Some("pivot"),
        )
        .await
        .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(seen_paths.lock().await.as_slice(), &[expected_remote]);
    kernel.dispose().await;
}

#[tokio::test]
async fn server_tunnel_evicts_and_closes_replaced_and_forgotten_and_stale_connections() {
    let kernel = HostKernel::new("cloud");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();
    let devices = Arc::new(DeviceRegistry::new(host.clone()));
    let tasks = Arc::new(TaskDispatcher::new(host, Arc::clone(&devices)));
    let alice = PrincipalContext {
        tenant_id: "t1".into(),
        user_id: "alice".into(),
        email: "alice@example.com".into(),
        role: "member".into(),
        permissions: BTreeSet::from(["*".into()]),
        auth_method: "jwt".into(),
    };

    let open_tunnel = |dev_id: &str| {
        let ((mut c_sink, c_stream), (s_sink, s_stream)) = ws_channel_pair(16);
        let d = Arc::clone(&devices);
        let t = Arc::clone(&tasks);
        let p = alice.clone();
        let handle = tokio::spawn(handle_device_tunnel(
            PluginWsSession {
                plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
                relative_path: "/device-tunnel".into(),
                path_params: Default::default(),
                query: Default::default(),
                principal: p,
                stream: Box::new(s_stream),
                sink: Box::new(s_sink),
            },
            d,
            t,
            None,
        ));
        let hello = DeviceTunnelFrame::DeviceHello {
            device_id: dev_id.into(),
            device_name: "Mac".into(),
            kind: DeviceKind::Desktop,
            platform: "macos".into(),
            arch: "aarch64".into(),
            app_version: "0.2.0".into(),
            capabilities: vec!["local_agent".into()],
            workspaces: vec![],
        };
        async move {
            c_sink
                .send_frame(WsFrame::Text(serde_json::to_string(&hello).unwrap()))
                .await
                .unwrap();
            let mut c_stream = c_stream;
            let ack = c_stream.next_frame().await.unwrap();
            assert!(matches!(ack, WsFrame::Text(s) if s.contains("hello_ack")));
            (c_sink, c_stream, handle)
        }
    };

    let (_sink1, mut stream1, h1) = open_tunnel("dev-replace").await;
    let (_sink2, mut stream2, h2) = open_tunnel("dev-replace").await;
    let closed1 = tokio::time::timeout(Duration::from_secs(2), stream1.next_frame())
        .await
        .expect("replaced tunnel must close promptly");
    assert!(matches!(closed1, Some(WsFrame::Close) | None));
    tokio::time::timeout(Duration::from_secs(2), h1)
        .await
        .unwrap()
        .unwrap();

    devices.forget_device(&alice, "dev-replace").await.unwrap();
    let closed2 = tokio::time::timeout(Duration::from_secs(2), stream2.next_frame())
        .await
        .expect("forgotten device tunnel must close promptly");
    assert!(matches!(closed2, Some(WsFrame::Close) | None));
    tokio::time::timeout(Duration::from_secs(2), h2)
        .await
        .unwrap()
        .unwrap();

    let (_sink3, mut stream3, h3) = open_tunnel("dev-stale").await;
    devices.backdate_last_seen_for_test(&alice, "dev-stale", 1);
    assert_eq!(devices.reap_stale(15).await, 1);
    let closed3 = tokio::time::timeout(Duration::from_secs(2), stream3.next_frame())
        .await
        .expect("reaped stale tunnel must close promptly");
    assert!(matches!(closed3, Some(WsFrame::Close) | None));
    tokio::time::timeout(Duration::from_secs(2), h3)
        .await
        .unwrap()
        .unwrap();

    kernel.dispose().await;
}

#[tokio::test]
async fn client_tunnel_watchdog_reconnects_after_missed_heartbeat_acks() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let ws_connections = Arc::new(AtomicUsize::new(0));
    let conn_clone = Arc::clone(&ws_connections);
    let app = Router::new()
        .route(
            "/api/v1/ws/ticket",
            post(|| async { Json(json!({ "ticket": "tkt-hb" })) }),
        )
        .route(
            "/api/v1/p/agistack.cloud-edge/ws/device-tunnel",
            get(move |ws: WebSocketUpgrade| {
                let count = Arc::clone(&conn_clone);
                async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let idx = count.fetch_add(1, Ordering::SeqCst);
                        while let Some(Ok(msg)) = socket.recv().await {
                            if let AxumWsMsg::Text(txt) = msg {
                                match serde_json::from_str::<DeviceTunnelFrame>(&txt) {
                                    Ok(DeviceTunnelFrame::DeviceHello { device_id, .. }) => {
                                        let ack = DeviceTunnelFrame::HelloAck {
                                            device_id,
                                            server_time_ms: 1,
                                        };
                                        let _ = socket
                                            .send(AxumWsMsg::Text(
                                                serde_json::to_string(&ack).unwrap().into(),
                                            ))
                                            .await;
                                    }
                                    Ok(DeviceTunnelFrame::Heartbeat { ts_ms, .. }) if idx > 0 => {
                                        let ack = DeviceTunnelFrame::HeartbeatAck { ts_ms };
                                        let _ = socket
                                            .send(AxumWsMsg::Text(
                                                serde_json::to_string(&ack).unwrap().into(),
                                            ))
                                            .await;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    })
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    client.set_test_net_policy(Some(loopback_test_policy()));
    client.set_tunnel_timings_for_test(Duration::from_millis(60), Duration::from_secs(30));
    let binding = CloudBinding {
        cloud_url: format!("http://{addr}"),
        token: "as_dev_hb".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "hb".into(),
        user_email: None,
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    };
    *client.binding.write().unwrap() = Some(binding.clone());
    client.spawn_tunnel(binding);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while ws_connections.load(Ordering::SeqCst) < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "client watchdog must reconnect after 2 missed HeartbeatAcks (conns={})",
            ws_connections.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    client.shutdown().await;
    kernel.dispose().await;
}

#[tokio::test]
async fn client_tunnel_halts_in_auth_required_on_401_without_retry_storm() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let ticket_calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&ticket_calls);
    let app = Router::new().route(
        "/api/v1/ws/ticket",
        post(move || {
            let calls = Arc::clone(&calls_clone);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::UNAUTHORIZED
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    client.set_test_net_policy(Some(loopback_test_policy()));
    let binding = CloudBinding {
        cloud_url: format!("http://{addr}"),
        token: "as_dev_revoked".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "revoked".into(),
        user_email: None,
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    };
    *client.binding.write().unwrap() = Some(binding.clone());
    client.spawn_tunnel(binding);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while client.status().tunnel_state != "auth_required" {
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected tunnel_state == auth_required, got {}",
            client.status().tunnel_state
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        ticket_calls.load(Ordering::SeqCst),
        1,
        "401 rejection must halt reconnect loop after a single attempt (no retry storm)"
    );

    client.shutdown().await;
    kernel.dispose().await;
}
