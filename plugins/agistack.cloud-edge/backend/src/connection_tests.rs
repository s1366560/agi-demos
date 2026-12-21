use super::*;
use agistack_runtime::ScopedSecretPort;
use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct Vault {
    deletes: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl ScopedSecretPort for Vault {
    async fn get_secret(&self, _: &str, _: &str, _: &str) -> RuntimeResult<Option<String>> {
        Ok(None)
    }
    async fn set_secret(&self, _: &str, _: &str, _: &str, _: &str) -> RuntimeResult<()> {
        Ok(())
    }
    async fn delete_secret(&self, _: &str, _: &str, _: &str) -> RuntimeResult<bool> {
        self.deletes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(true)
    }
}

async fn setup() -> (HostKernel, Arc<CloudEdgeClient>, TcpListener) {
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(Vault::default()));
    let probe = Arc::new(Capture::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let client = CloudEdgeClient::new(probe.0.get().unwrap().clone(), "desktop".into()).unwrap();
    client.set_test_net_policy(Some(test_loopback_policy()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    (kernel, Arc::new(client), listener)
}

fn connect_request(listener: &TcpListener) -> ConnectCloudRequest {
    ConnectCloudRequest {
        cloud_url: format!("http://{}", listener.local_addr().unwrap()),
        token: Some("fixture-only".into()),
        device_name: Some("new device name".into()),
        ..Default::default()
    }
}

async fn accept(listener: &TcpListener, path: &str) -> TcpStream {
    let (mut stream, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut request = vec![];
    while !request.ends_with(b"\r\n\r\n") {
        assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
    }
    assert!(request.starts_with(path.as_bytes()));
    stream
}

async fn reply(mut stream: TcpStream, body: Value) {
    let text = body.to_string();
    let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len());
    stream.write_all(response.as_bytes()).await.unwrap();
}

async fn handshake(
    listener: &TcpListener,
) -> (tokio_tungstenite::WebSocketStream<TcpStream>, String) {
    reply(
        accept(listener, "POST /api/v1/ws/ticket ").await,
        json!({"ticket":"fixture"}),
    )
    .await;
    let (stream, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    loop {
        let text = timeout(Duration::from_secs(3), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        if let DeviceTunnelFrame::DeviceHello { device_id, .. } =
            serde_json::from_str(&text).unwrap()
        {
            return (ws, device_id);
        }
    }
}

#[tokio::test]
async fn only_a_current_desktop_can_clear_its_cloud_credential() {
    use std::sync::atomic::Ordering;
    let (kernel, client, _) = setup().await;
    let vault = Arc::new(Vault::default());
    kernel.attach_secret_port(vault.clone());
    let cloud = CloudEdgeClient::new(client.host.clone(), "cloud".into()).unwrap();
    cloud.disconnect().await;
    assert_eq!(vault.deletes.load(Ordering::SeqCst), 0);
    client.disconnect().await;
    assert_eq!(vault.deletes.load(Ordering::SeqCst), 1);
    kernel.dispose().await;
    assert!(!client.host.is_current());
    client.disconnect().await;
    assert_eq!(vault.deletes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn identity_rejection_keeps_the_original_name_and_unbound_state() {
    let (kernel, client, listener) = setup().await;
    let original = client.device_name();
    let request = connect_request(&listener);
    let owner = PrincipalContext::local_desktop();
    let (result, ()) = tokio::join!(client.connect(&owner, request), async {
        reply(accept(&listener, "GET /api/v1/auth/me ").await, json!({})).await;
    });
    assert!(result.is_err());
    assert_eq!(client.device_name(), original);
    assert!(!client.status().connected);
    kernel.dispose().await;
}

#[tokio::test]
async fn disconnect_supersedes_an_inflight_identity_check() {
    let (kernel, client, listener) = setup().await;
    let original = client.device_name();
    let request = connect_request(&listener);
    let pending = client.clone();
    let connecting = tokio::spawn(async move {
        pending
            .connect(&PrincipalContext::local_desktop(), request)
            .await
    });
    let response = accept(&listener, "GET /api/v1/auth/me ").await;
    timeout(Duration::from_secs(1), client.disconnect())
        .await
        .unwrap();
    reply(response, json!({"user_id":"user","tenant_id":"default"})).await;
    let result = connecting.await.unwrap();
    assert!(result.is_err());
    assert_eq!(client.device_name(), original);
    assert_eq!(client.status().tunnel_state, "disconnected");
    assert!(client.status().cloud_url.is_empty());
    kernel.dispose().await;
}

#[tokio::test]
async fn connected_requires_a_matching_hello_ack_and_stops_after_disconnect() {
    let (kernel, client, listener) = setup().await;
    let request = connect_request(&listener);
    let owner = PrincipalContext::local_desktop();
    let (response, ()) = tokio::join!(client.connect(&owner, request), async {
        reply(
            accept(&listener, "GET /api/v1/auth/me ").await,
            json!({"user_id":"user","tenant_id":"default"}),
        )
        .await
    });
    let state = response.unwrap();
    assert_eq!(state.device_name, "new device name");
    let (mut ws, _) = handshake(&listener).await;
    assert!(!client.status().connected);
    ws.send(Message::Text(
        json!({"type":"hello_ack","device_id":"wrong","server_time_ms":10}).to_string(),
    ))
    .await
    .unwrap();
    let (mut ws, device_id) = handshake(&listener).await;
    assert!(!client.status().connected);
    ws.send(Message::Text(
        json!({"type":"hello_ack","device_id":device_id,"server_time_ms":10}).to_string(),
    ))
    .await
    .unwrap();
    timeout(Duration::from_secs(2), async {
        while !client.status().connected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(client.status().last_error.is_none());
    client.disconnect().await;
    assert_eq!(client.status().tunnel_state, "disconnected");
    assert!(client.status().cloud_url.is_empty());
    kernel.dispose().await;
}

#[test]
fn cloud_endpoint_requires_tls_except_for_loopback_and_omits_credentials() {
    for bad in [
        "http://cloud.example.test",
        "https://user@example.test",
        "https://cloud.example.test?param=1",
        "https://cloud.example.test#fragment",
        "file:///tmp/no-host",
    ] {
        assert!(endpoint(bad).is_err());
    }
    for url in [
        "http://127.0.0.1:8000",
        "http://[::1]:9000",
        "http://localhost:8000",
        "https://cloud.example.test/base",
    ] {
        assert_eq!(endpoint(&format!("{url}/")).unwrap(), url);
    }
}

#[tokio::test]
async fn missing_heartbeat_ack_reconnects_even_if_peer_sends_unrelated_frames() {
    let (kernel, client, listener) = setup().await;
    let binding = CloudBinding {
        cloud_url: connect_request(&listener).cloud_url,
        token: "fixture-only".into(),
        scope: "fixture".into(),
        user_email: None,
        tenant_id: Some("tenant".into()),
        user_id: "alice".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: Default::default(),
        device_token_key_id: None,
        auth_required: false,
    };
    *client.binding.write().unwrap() = Some(binding.clone());
    client.connection.lock().await.task = Some(tokio::spawn(
        client
            .clone()
            .run_tunnel_loop(binding, Duration::from_millis(150)),
    ));
    let (mut ws, device_id) = handshake(&listener).await;
    let hello = json!({"type":"hello_ack","device_id":device_id,"server_time_ms":10});
    ws.send(Message::Text(hello.to_string())).await.unwrap();
    for _ in 0..2 {
        let msg = timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let frame: DeviceTunnelFrame = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
        let DeviceTunnelFrame::Heartbeat { ts_ms, .. } = frame else {
            panic!("expected heartbeat")
        };
        ws.send(Message::Text(
            json!({"type":"heartbeat_ack","ts_ms":ts_ms}).to_string(),
        ))
        .await
        .unwrap();
    }
    assert!(client.status().connected);
    ws.send(Message::Text(
        json!({"type":"heartbeat_ack","ts_ms":0}).to_string(),
    ))
    .await
    .unwrap();
    let (mut reconnected, again) = handshake(&listener).await;
    assert_eq!(again, device_id);
    let state = client.status();
    assert!(!state.connected);
    assert_eq!(
        state.last_error.as_deref(),
        Some("device heartbeat timeout")
    );
    reconnected
        .send(Message::Text(hello.to_string()))
        .await
        .unwrap();
    timeout(Duration::from_secs(2), async {
        while !client.status().connected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    client.disconnect().await;
    assert!(client.status().last_error.is_none());
    kernel.dispose().await;
}

#[tokio::test]
async fn an_older_verified_connection_cannot_overwrite_a_more_recent_binding() {
    let (kernel, client, listener) = setup().await;
    let mut first = connect_request(&listener);
    first.device_name = Some("earlier".into());
    let pending = client.clone();
    let older = tokio::spawn(async move {
        pending
            .connect(&PrincipalContext::local_desktop(), first)
            .await
    });
    let late_response = accept(&listener, "GET /api/v1/auth/me ").await;
    let identity = PrincipalContext::local_desktop();
    let (response, ()) = tokio::join!(
        client.connect(&identity, connect_request(&listener)),
        async {
            reply(
                accept(&listener, "GET /api/v1/auth/me ").await,
                json!({"user_id":"current","tenant_id":"new"}),
            )
            .await;
        }
    );
    assert!(response.is_ok());
    reply(late_response, json!({"user_id":"older","tenant_id":"old"})).await;
    assert!(older.await.unwrap().is_err());
    assert_eq!(client.status().tenant_id.as_deref(), Some("new"));
    assert_eq!(client.device_name(), "new device name");
    client.disconnect().await;
    kernel.dispose().await;
}

#[tokio::test]
async fn a_device_rejects_unsolicited_approval_frames_even_for_an_active_session() {
    use agistack_harness::event_contracts::TOPIC_AGENT_CMD_APPROVAL;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (kernel, client, _listener) = setup().await;
    let effects = agistack_runtime::EffectStack::new();
    let approved = Arc::new(AtomicBool::new(false));
    let flag = approved.clone();
    kernel
        .events()
        .handle(
            "agistack.agent-runtime",
            TOPIC_AGENT_CMD_APPROVAL,
            Arc::new(move |_| {
                flag.store(true, Ordering::SeqCst);
                Box::pin(async { Ok(json!({})) })
            }),
            &effects,
        )
        .unwrap();
    client
        .dispatched_task_sessions
        .write()
        .unwrap()
        .insert(device_receipts::key("owner", "job"), "active".into());
    let (tx, _rx) = mpsc::channel(1);
    client
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::TaskApprovalResolve {
                task_id: "job".into(),
                call_id: "unverified".into(),
                decision: "approve_once".into(),
            },
            tx,
            "owner",
        )
        .await;
    assert!(!approved.load(Ordering::SeqCst));
    effects.dispose_sync();
    kernel.dispose().await;
}
