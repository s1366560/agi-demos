//! M1B Iteration 2 regression tests for `agistack.cloud-edge`:
//! - `MEDIUM-6`: legacy synchronous `POST /sessions/{id}/messages` without `operation_id`
//! - `B2`: `tunnel_server` sole-sender move & `disconnect_tunnel` `close_token` cancel
//! - `B3`: `DeviceRegistry::reap_stale()` tenant/user-scoped event publication
//! - `B5`: narrow `is_auth_rejection_text` & proxy WS ticket 401 -> persisted `auth_required`
//! - `MEDIUM-7`: explicit JWT exchange, 403 viewer rejection, and 404-only fallback

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_cloud_edge_contracts::{
    ConnectCloudRequest, DeviceKind, DeviceTunnelFrame, ExecutionTarget,
};
use agistack_contracts::recovery::{FailureDomain, FailureInfo};
use agistack_contracts::{
    ClientWireCommand, ContentBlockDto, ServerWireFrame, SessionEventDto, SessionEventPayloadDto,
    StreamFrameDto,
};
use agistack_harness::event_contracts::{
    TOPIC_WIRE_ERROR, TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME,
};
use agistack_net_guard::NetGuardPolicy;
use agistack_plugin_sdk::native::{PluginManifestV2, ZeroPrivilegePlugin};
use agistack_runtime::{
    ws_channel_pair, HostKernel, PluginWsSession, PrincipalContext, ScopedSecretPort, WsFrame,
    WsSink, WsStream,
};
use async_trait::async_trait;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::*;
use crate::binding_store::{SECRET_CLOUD_AUTH_TOKEN, STORAGE_CLOUD_BINDING};
use crate::device_registry::{DeviceRegistry, TOPIC_DEVICE_CHANGED};
use crate::task_dispatcher::TaskDispatcher;
use crate::tunnel_client::is_auth_rejection_text;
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

#[derive(Default)]
struct MemSecrets(std::sync::RwLock<BTreeMap<(String, String, String), String>>);

#[async_trait]
impl ScopedSecretPort for MemSecrets {
    async fn get_secret(
        &self,
        tenant_id: &str,
        namespace: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        Ok(self
            .0
            .read()
            .unwrap()
            .get(&(tenant_id.into(), namespace.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        namespace: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.0.write().unwrap().insert(
            (tenant_id.into(), namespace.into(), key.into()),
            value.into(),
        );
        Ok(())
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        namespace: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        Ok(self
            .0
            .write()
            .unwrap()
            .remove(&(tenant_id.into(), namespace.into(), key.into()))
            .is_some())
    }
}

#[tokio::test]
async fn legacy_sync_cloud_turn_without_operation_id_streams_wire_and_returns_final_text() {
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
            "test.sync.observer",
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
            post(|| async { Json(json!({ "ticket": "tkt-sync-1" })) }),
        )
        .route(
            "/api/v1/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(AxumWsMsg::Text(txt))) = socket.recv().await {
                        if let Ok(ClientWireCommand::SendMessage {
                            session_id: target_sid,
                            ..
                        }) = serde_json::from_str::<ClientWireCommand>(&txt)
                        {
                            let frames = [
                                // Unrelated operation error MUST be ignored and NOT abort the turn.
                                ServerWireFrame::Error {
                                    session_id: Some(target_sid.clone()),
                                    operation_id: Some("unrelated-op".into()),
                                    failure: Some(FailureInfo::new(
                                        FailureDomain::Transport,
                                        "UNRELATED_ERR",
                                    )),
                                    message: "unrelated op failed".into(),
                                },
                                ServerWireFrame::StreamFrame {
                                    session_id: target_sid.clone(),
                                    frame: StreamFrameDto::TextDelta {
                                        turn: 1,
                                        step: 1,
                                        text: "Hello sync ".into(),
                                    },
                                },
                                ServerWireFrame::StreamFrame {
                                    session_id: target_sid.clone(),
                                    frame: StreamFrameDto::TextDelta {
                                        turn: 1,
                                        step: 1,
                                        text: "cloud!".into(),
                                    },
                                },
                                ServerWireFrame::SessionEvent {
                                    session_id: target_sid.clone(),
                                    event: SessionEventDto {
                                        ignorable: false,
                                        seq: 1,
                                        timestamp_ms: 100,
                                        event_type: "step_end".into(),
                                        text: None,
                                        payload: SessionEventPayloadDto::StepEnd {
                                            turn: 1,
                                            step: 1,
                                        },
                                    },
                                },
                                ServerWireFrame::SessionEvent {
                                    session_id: target_sid.clone(),
                                    event: SessionEventDto {
                                        ignorable: false,
                                        seq: 2,
                                        timestamp_ms: 101,
                                        event_type: "assistant_message".into(),
                                        text: Some("Hello sync cloud!".into()),
                                        payload: SessionEventPayloadDto::AssistantMessage {
                                            turn: 1,
                                            step: 1,
                                            content: vec![ContentBlockDto::Text {
                                                text: "Hello sync cloud!".into(),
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
                                        seq: 3,
                                        timestamp_ms: 102,
                                        event_type: "turn_end".into(),
                                        text: None,
                                        payload: SessionEventPayloadDto::TurnEnd {
                                            turn: 1,
                                            reason: "completed".into(),
                                        },
                                    },
                                },
                            ];
                            for f in frames {
                                let s = serde_json::to_string(&f).unwrap();
                                let _ = socket.send(AxumWsMsg::Text(s.into())).await;
                            }
                            break;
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
        token: "as_dev_sync".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "scope-sync".into(),
        user_email: None,
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    });

    let res = tokio::time::timeout(
        Duration::from_secs(5),
        client.proxy_turn_to_cloud(
            &PrincipalContext::local_desktop(),
            "local-sync-1",
            &ExecutionTarget::Cloud,
            RemoteTurn::Dispatch {
                message: "hello sync",
                preset_id: None,
                operation_id: None,
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(res["session_id"], "local-sync-1");
    assert_eq!(res["execution_target"], "cloud");
    assert_eq!(res["reason"], "completed");
    assert_eq!(res["turn"], 1);
    assert!(res["steps_executed"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(res["final_text"], "Hello sync cloud!");

    let mut received = Vec::new();
    while let Ok(item) = ev_rx.try_recv() {
        received.push(item);
    }
    assert!(
        received.iter().any(|(t, _)| t == TOPIC_WIRE_STREAM_FRAME),
        "sync turn must still stream live wire frames"
    );
    assert!(
        !received.iter().any(|(t, _)| t == TOPIC_WIRE_ERROR),
        "unrelated error frame must not be forwarded"
    );
    assert!(client.active_ws_bridges.read().unwrap().is_empty());
    kernel.dispose().await;
}

#[tokio::test]
async fn reap_stale_publishes_device_changed_strictly_to_owning_tenant_and_user() {
    let kernel = HostKernel::new("cloud");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();
    let devices = Arc::new(DeviceRegistry::new(host));

    let (tb_tx, mut tb_rx) = mpsc::unbounded_channel();
    let (def_tx, mut def_rx) = mpsc::unbounded_channel();
    kernel.events().subscribe(
        "obs.tenant_b",
        TOPIC_DEVICE_CHANGED,
        "tenant-b",
        Arc::new(move |env| {
            let tx = tb_tx.clone();
            Box::pin(async move {
                let _ = tx.send(env);
            })
        }),
        kernel.context().effects(),
    );
    kernel.events().subscribe(
        "obs.default",
        TOPIC_DEVICE_CHANGED,
        "default",
        Arc::new(move |env| {
            let tx = def_tx.clone();
            Box::pin(async move {
                let _ = tx.send(env);
            })
        }),
        kernel.context().effects(),
    );

    let bob = PrincipalContext {
        tenant_id: "tenant-b".into(),
        user_id: "bob".into(),
        email: "bob@tenant-b.test".into(),
        role: "member".into(),
        permissions: BTreeSet::from(["*".into()]),
        auth_method: "jwt".into(),
    };
    let (tx, _rx) = mpsc::channel(4);
    devices
        .register_tunnel_device(
            &bob,
            crate::device_registry::TunnelDeviceInfo {
                device_id: "dev-bob-1".into(),
                device_name: "Bob Laptop".into(),
                kind: DeviceKind::Desktop,
                platform: "linux".into(),
                arch: "x86_64".into(),
                app_version: "0.2.0".into(),
                capabilities: vec![],
                workspaces: vec![],
            },
            "conn-bob-1".into(),
            tx,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();

    // Drain the registration event before testing reap_stale.
    let _ = tokio::time::timeout(Duration::from_secs(1), tb_rx.recv()).await;
    assert!(def_rx.try_recv().is_err());

    devices.backdate_last_seen_for_test(&bob, "dev-bob-1", 1);
    assert_eq!(devices.reap_stale(15).await, 1);

    let env = tokio::time::timeout(Duration::from_secs(1), tb_rx.recv())
        .await
        .expect("tenant-b must receive stale device event")
        .expect("channel open");
    assert_eq!(env.tenant_id, "tenant-b");
    assert_eq!(env.user_id, "bob");
    assert!(!env.caller_superadmin);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        def_rx.try_recv().is_err(),
        "default tenant must receive 0 events from tenant-b reap_stale"
    );

    kernel.dispose().await;
}

#[tokio::test]
async fn tunnel_server_closes_when_disconnect_tunnel_cancels_token_and_drops_sole_sender() {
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
        email: "alice@t1.test".into(),
        role: "member".into(),
        permissions: BTreeSet::from(["*".into()]),
        auth_method: "jwt".into(),
    };

    let ((mut c_sink, mut c_stream), (s_sink, s_stream)) = ws_channel_pair(16);
    let handle = tokio::spawn(handle_device_tunnel(
        PluginWsSession {
            plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
            relative_path: "/device-tunnel".into(),
            path_params: Default::default(),
            query: Default::default(),
            principal: alice.clone(),
            stream: Box::new(s_stream),
            sink: Box::new(s_sink),
        },
        Arc::clone(&devices),
        Arc::clone(&tasks),
        None,
    ));

    let hello = DeviceTunnelFrame::DeviceHello {
        device_id: "dev-sole-tx".into(),
        device_name: "Mac".into(),
        kind: DeviceKind::Desktop,
        platform: "linux".into(),
        arch: "x86_64".into(),
        app_version: "0.2.0".into(),
        capabilities: vec![],
        workspaces: vec![],
    };
    c_sink
        .send_frame(WsFrame::Text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    let ack = c_stream.next_frame().await.unwrap();
    assert!(matches!(ack, WsFrame::Text(s) if s.contains("hello_ack")));
    assert!(devices.has_tunnel(&alice, "dev-sole-tx", None));

    // Extract registered connection_id via forget/disconnect check by calling disconnect_tunnel
    // directly with the live connection id.
    let conn_id = devices
        .connection_id_for_test(&alice, "dev-sole-tx")
        .expect("live tunnel must be registered");
    devices
        .disconnect_tunnel(&alice, "dev-sole-tx", &conn_id)
        .await;
    assert!(!devices.has_tunnel(&alice, "dev-sole-tx", None));

    let closed = tokio::time::timeout(Duration::from_secs(2), c_stream.next_frame())
        .await
        .expect("disconnect_tunnel must close tunnel promptly");
    assert!(matches!(closed, Some(WsFrame::Close) | None));
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
    kernel.dispose().await;
}

#[test]
fn is_auth_rejection_text_ignores_ports_and_timeouts_but_matches_http_401_403() {
    assert!(!is_auth_rejection_text(
        "tunnel connect failed: connection refused to 127.0.0.1:40123"
    ));
    assert!(!is_auth_rejection_text(
        "tunnel connect failed: tcp connect to 127.0.0.1:40300 failed"
    ));
    assert!(!is_auth_rejection_text("timed out after 401ms"));
    assert!(!is_auth_rejection_text(
        "HTTP error: 500 Internal Server Error"
    ));
    assert!(!is_auth_rejection_text("HTTP error: 4010 custom"));

    assert!(is_auth_rejection_text(
        "tunnel connect failed: WebSocket handshake failed: HTTP error: 401 Unauthorized"
    ));
    assert!(is_auth_rejection_text(
        "cloud ws bridge connect failed: HTTP error: 403 Forbidden"
    ));
    assert!(is_auth_rejection_text("status code 401"));
    assert!(is_auth_rejection_text("status code 403"));
}

#[tokio::test]
async fn proxy_ws_ticket_401_halts_in_auth_required_persists_flag_and_skips_startup_probe() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(MemSecrets::default()));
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

    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    client.set_test_net_policy(Some(loopback_test_policy()));
    let binding = CloudBinding {
        cloud_url: format!("http://{addr}"),
        token: "as_dev_revoked_proxy".into(),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        scope: "scope-401".into(),
        user_email: None,
        tenant_id: Some("acme".into()),
        device_token_key_id: None,
        auth_required: false,
    };
    save_persisted_binding(&host, &binding, "My Mac")
        .await
        .unwrap();
    *client.binding.write().unwrap() = Some(binding);

    let err = client
        .proxy_turn_to_cloud(
            &PrincipalContext::local_desktop(),
            "local-401",
            &ExecutionTarget::Cloud,
            RemoteTurn::Dispatch {
                message: "hi",
                preset_id: None,
                operation_id: Some("op-401"),
            },
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("401"));
    assert_eq!(client.status().tunnel_state, "auth_required");
    assert_eq!(ticket_calls.load(Ordering::SeqCst), 1);

    let stored: Value = host
        .storage_get("default", STORAGE_CLOUD_BINDING)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored["auth_required"], true);

    // Fresh client restoring persisted binding with auth_required=true must NOT hit /ws/ticket!
    let client2 = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    client2.set_test_net_policy(Some(loopback_test_policy()));
    client2.restore_binding().await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(client2.status().tunnel_state, "auth_required");
    assert_eq!(
        ticket_calls.load(Ordering::SeqCst),
        1,
        "restore_binding must skip startup 401 probe when auth_required=true"
    );

    client.shutdown().await;
    client2.shutdown().await;
    kernel.dispose().await;
}

#[tokio::test]
async fn connect_exchanges_explicit_jwt_rejects_viewer_403_and_falls_back_only_on_404() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(MemSecrets::default()));
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let dev_token_calls = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(std::sync::RwLock::new("mint".to_string()));
    let dt_calls = Arc::clone(&dev_token_calls);
    let dt_mode = Arc::clone(&mode);

    let app = Router::new()
        .route(
            "/api/v1/auth/login",
            post(|| async { Json(json!({ "token": "eyJ1c2VyIjoiYSJ9.c2lnbmF0dXJl" })) }),
        )
        .route(
            "/api/v1/auth/device-tokens",
            post(move || {
                let calls = Arc::clone(&dt_calls);
                let mode = Arc::clone(&dt_mode);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let m = mode.read().unwrap().clone();
                    match m.as_str() {
                        "mint" => (
                            StatusCode::OK,
                            Json(json!({
                                "key_id": "key-dev-99",
                                "device_id": "dev-1",
                                "prefix": "as_dev_abc",
                                "token": "as_dev_minted_secret_token",
                                "role": "member"
                            })),
                        ),
                        "forbidden" => (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "viewer role cannot mint device tokens" })),
                        ),
                        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))),
                    }
                }
            }),
        )
        .route(
            "/api/v1/auth/me",
            get(|| async {
                Json(json!({
                    "user_id": "u-1",
                    "tenant_id": "acme",
                    "email": "alice@acme.io",
                    "role": "member",
                    "project_id": "default"
                }))
            }),
        )
        .route(
            "/api/v1/ws/ticket",
            post(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    client.set_test_net_policy(Some(loopback_test_policy()));

    // 1. Explicit 2-part session JWT in req.token exchanges via /api/v1/auth/device-tokens.
    client
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: Some("eyJ1c2VyIjoiYSJ9.c2lnbmF0dXJl".into()),
                email: None,
                password: None,
                device_name: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(dev_token_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        host.secret_get("default", SECRET_CLOUD_AUTH_TOKEN)
            .await
            .unwrap()
            .as_deref(),
        Some("as_dev_minted_secret_token")
    );
    client.disconnect().await;

    // 2. Explicit as_dev_ and as_sk_ tokens skip /api/v1/auth/device-tokens.
    for existing in ["as_dev_existing_token", "as_sk_existing_token"] {
        client
            .connect(
                &PrincipalContext::local_desktop(),
                ConnectCloudRequest {
                    cloud_url: format!("http://{addr}"),
                    token: Some(existing.into()),
                    email: None,
                    password: None,
                    device_name: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(dev_token_calls.load(Ordering::SeqCst), 1);
        client.disconnect().await;
    }

    // 3. 403 Forbidden from /api/v1/auth/device-tokens fails connect() immediately without persisting.
    *mode.write().unwrap() = "forbidden".into();
    let viewer_email_err = client
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: None,
                email: Some("viewer@acme.io".into()),
                password: Some("pass".into()),
                device_name: None,
            },
        )
        .await
        .unwrap_err();
    assert!(viewer_email_err.to_string().contains("403"));
    assert!(client.binding.read().unwrap().is_none());

    let viewer_jwt_err = client
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: Some("eyJ1c2VyIjoidmlld2VyIn0.c2lnbmF0dXJl".into()),
                email: None,
                password: None,
                device_name: None,
            },
        )
        .await
        .unwrap_err();
    assert!(viewer_jwt_err.to_string().contains("403"));
    assert!(client.binding.read().unwrap().is_none());

    // 4. 404 Not Found falls back cleanly to the original JWT.
    *mode.write().unwrap() = "not_found".into();
    client
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: Some("eyJ1c2VyIjoiYSJ9.c2lnbmF0dXJl".into()),
                email: None,
                password: None,
                device_name: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        client.binding.read().unwrap().as_ref().unwrap().token,
        "eyJ1c2VyIjoiYSJ9.c2lnbmF0dXJl"
    );

    client.disconnect().await;
    kernel.dispose().await;
}
