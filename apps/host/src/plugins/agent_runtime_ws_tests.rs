//! Real `/api/v1/ws` WebSocket multi-tenant session isolation and RBAC tests.

use std::sync::Arc;
use std::time::Duration;

use agistack_api::{build_router, ApiState};
use agistack_contracts::{ClientWireCommand, ServerWireFrame};
use agistack_vault_auth::{TenantRole, TenantUserStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::agent_runtime::AGENT_RUNTIME_PLUGIN_ID;
use super::agent_runtime_tests::boot_cloud_agent_stack;

struct RawWsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl RawWsClient {
    async fn connect(addr: std::net::SocketAddr, path_and_query: &str, api_key: &str) -> Self {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             X-Api-Key: {api_key}\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "WS handshake closed prematurely");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_str = String::from_utf8_lossy(&buf[..header_end]);
        assert!(
            header_str.starts_with("HTTP/1.1 101"),
            "expected 101 Switching Protocols, got: {header_str}"
        );
        buf.drain(..header_end);
        Self { stream, buf }
    }

    async fn send_cmd(&mut self, cmd: &ClientWireCommand) {
        let payload = serde_json::to_vec(cmd).unwrap();
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81); // FIN + Text
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn read_exact_buffered(&mut self, len: usize) -> Option<Vec<u8>> {
        let mut tmp = [0u8; 2048];
        while self.buf.len() < len {
            let n = self.stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let out = self.buf[..len].to_vec();
        self.buf.drain(..len);
        Some(out)
    }

    async fn recv_frame(&mut self, timeout_ms: u64) -> Option<ServerWireFrame> {
        tokio::time::timeout(Duration::from_millis(timeout_ms), async {
            loop {
                let hdr = self.read_exact_buffered(2).await?;
                let opcode = hdr[0] & 0x0f;
                let masked = (hdr[1] & 0x80) != 0;
                let mut len = (hdr[1] & 0x7f) as usize;
                if len == 126 {
                    let ext = self.read_exact_buffered(2).await?;
                    len = u16::from_be_bytes([ext[0], ext[1]]) as usize;
                } else if len == 127 {
                    let ext = self.read_exact_buffered(8).await?;
                    len = u64::from_be_bytes(ext.try_into().unwrap()) as usize;
                }
                let mask_key = if masked {
                    Some(self.read_exact_buffered(4).await?)
                } else {
                    None
                };
                let mut payload = self.read_exact_buffered(len).await?;
                if let Some(m) = mask_key {
                    for (i, b) in payload.iter_mut().enumerate() {
                        *b ^= m[i % 4];
                    }
                }
                match opcode {
                    0x1 => {
                        let frame: ServerWireFrame = serde_json::from_slice(&payload).unwrap();
                        return Some(frame);
                    }
                    0x9 => {
                        let _ = self.stream.write_all(&[0x8A, 0x80, 0, 0, 0, 0]).await;
                    }
                    0x8 => return None,
                    _ => {}
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

#[tokio::test]
async fn real_websocket_enforces_read_perm_and_session_tenant_isolation() {
    let dir = std::env::temp_dir().join(format!("agistack-ws-mt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("agistack.db");

    let (kernel, pm, harness, sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity
        .bootstrap_superadmin_if_empty("root@cloud.test", "Root", "Str0ngRootPass!", "default")
        .unwrap();
    identity.ensure_tenant("tenant-a", "Tenant A").unwrap();
    identity.ensure_tenant("tenant-b", "Tenant B").unwrap();

    let (user_a, _) = identity
        .create_user(
            "a@ta.test",
            "User A",
            "Str0ngPassA!",
            "tenant-a",
            TenantRole::Member,
        )
        .unwrap();
    let (viewer_a, _) = identity
        .create_user(
            "v@ta.test",
            "Viewer A",
            "Str0ngPassV!",
            "tenant-a",
            TenantRole::Viewer,
        )
        .unwrap();
    let (user_b, _) = identity
        .create_user(
            "b@tb.test",
            "User B",
            "Str0ngPassB!",
            "tenant-b",
            TenantRole::Member,
        )
        .unwrap();
    let (sa_user, _, _) = identity
        .authenticate_user("root@cloud.test", "Str0ngRootPass!", None)
        .unwrap();

    let (_, key_a) = identity
        .mint_tenant_api_key("tenant-a", &user_a.id, "k-a", TenantRole::Member)
        .unwrap();
    let (_, key_viewer_a) = identity
        .mint_tenant_api_key("tenant-a", &viewer_a.id, "k-va", TenantRole::Viewer)
        .unwrap();
    let (_, key_b) = identity
        .mint_tenant_api_key("tenant-b", &user_b.id, "k-b", TenantRole::Member)
        .unwrap();
    let (_, key_sa) = identity
        .mint_tenant_api_key("default", &sa_user.id, "k-sa", TenantRole::Superadmin)
        .unwrap();

    let sess_a = "sess-ws-tenant-a";
    harness
        .create_session_header_for_tenant(sess_a, "tenant-a", Some("WS Alpha".into()), None, None)
        .await
        .unwrap();

    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(crate::HostIdentity {
        desktop: false,
        identity: Arc::clone(&identity),
    }));
    let state = ApiState::new("cloud", kernel.clone(), Arc::clone(&pm), identity)
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Tenant B connecting with `?session_id=<tenant_a>` gets Error and is NOT subscribed.
    let mut ws_b_query = RawWsClient::connect(
        addr,
        &format!("/api/v1/ws?session_id={sess_a}"),
        &key_b.plaintext_once,
    )
    .await;
    let frame = ws_b_query.recv_frame(2000).await.unwrap();
    assert!(
        matches!(frame, ServerWireFrame::Error { ref message, .. } if message.contains("cross-tenant") || message.contains("permission denied")),
        "expected cross-tenant Error on ?session_id=, got {frame:?}"
    );

    // 2. Tenant B explicit Subscribe, SendMessage, Steer, Cancel, ResolveApproval all fail closed.
    let mut ws_b = RawWsClient::connect(addr, "/api/v1/ws", &key_b.plaintext_once).await;
    for cmd in [
        ClientWireCommand::Subscribe {
            session_id: sess_a.into(),
            after_seq: None,
        },
        ClientWireCommand::SendMessage {
            operation_id: None,
            session_id: sess_a.into(),
            message: "hijack".into(),
            preset_id: None,
            attachment_ids: vec![],
        },
        ClientWireCommand::Steer {
            operation_id: None,
            expected_turn: None,
            session_id: sess_a.into(),
            message: "hijack".into(),
        },
        ClientWireCommand::Cancel {
            operation_id: None,
            expected_turn: None,
            session_id: sess_a.into(),
        },
        ClientWireCommand::ResolveApproval {
            operation_id: None,
            expected_turn: None,
            expected_approval_ms: None,
            session_id: sess_a.into(),
            call_id: "c1".into(),
            decision: "deny".into(),
            text: None,
        },
    ] {
        ws_b.send_cmd(&cmd).await;
        let resp = ws_b.recv_frame(2000).await.unwrap();
        assert!(
            matches!(resp, ServerWireFrame::Error { .. }),
            "tenant-b command {cmd:?} must return Error, got {resp:?}"
        );
    }

    // 3. Tenant A Viewer lacks :write and gets forbidden error on SendMessage.
    let mut ws_viewer =
        RawWsClient::connect(addr, "/api/v1/ws", &key_viewer_a.plaintext_once).await;
    ws_viewer
        .send_cmd(&ClientWireCommand::SendMessage {
            operation_id: Some("denied-op".into()),
            session_id: sess_a.into(),
            message: "nope".into(),
            preset_id: None,
            attachment_ids: vec![],
        })
        .await;
    let resp = ws_viewer.recv_frame(2000).await.unwrap();
    assert!(
        matches!(&resp, ServerWireFrame::Error { message, operation_id:Some(op), session_id:Some(sid), failure:Some(f) } if message.contains("agistack.agent-runtime:write") && op=="denied-op" && sid==sess_a && f.operation_id.as_ref()==Some(op)),
        "viewer must be forbidden from SendMessage, got {resp:?}"
    );

    // 4. Tenant A subscribes -> gets Projection, sends message -> receives live wire frames,
    //    while Tenant B receives ZERO leaked wire frames.
    let mut ws_a = RawWsClient::connect(addr, "/api/v1/ws", &key_a.plaintext_once).await;
    ws_a.send_cmd(&ClientWireCommand::Subscribe {
        session_id: sess_a.into(),
        after_seq: None,
    })
    .await;
    let snap = ws_a.recv_frame(2000).await.unwrap();
    assert!(matches!(
        snap,
        ServerWireFrame::Projection { ref session_id, .. } if session_id == sess_a
    ));

    ws_a.send_cmd(&ClientWireCommand::SendMessage {
        operation_id: Some("live-ack".into()),
        session_id: sess_a.into(),
        message: "hello from tenant a".into(),
        preset_id: None,
        attachment_ids: vec![],
    })
    .await;
    let live = ws_a.recv_frame(3000).await.unwrap();
    assert!(
        matches!(
            live,
            ServerWireFrame::SessionEvent { ref session_id, .. }
                | ServerWireFrame::StreamFrame { ref session_id, .. }
                | ServerWireFrame::Projection { ref session_id, .. }
                if session_id == sess_a
        ),
        "expected live wire frame for tenant-a, got {live:?}"
    );
    assert!(
        ws_b.recv_frame(300).await.is_none(),
        "tenant-b must receive zero leaked wire frames"
    );
    assert!(
        ws_b_query.recv_frame(300).await.is_none(),
        "tenant-b ?session_id= socket must receive zero leaked wire frames"
    );

    // A reconnect with the same ID must not cause a second turn. A
    // divergent body is an explicit, scoped conflict.
    let mut reconnected = RawWsClient::connect(addr, "/api/v1/ws", &key_a.plaintext_once).await;
    for text in ["hello from tenant a", "different"] {
        reconnected
            .send_cmd(&ClientWireCommand::SendMessage {
                operation_id: Some("live-ack".into()),
                session_id: sess_a.into(),
                message: text.into(),
                preset_id: None,
                attachment_ids: vec![],
            })
            .await;
    }
    let conflict = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(ServerWireFrame::Error {
                failure: Some(f), ..
            }) = reconnected.recv_frame(500).await
            {
                break f;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(conflict.code, "OPERATION_CONFLICT");
    assert_eq!(conflict.operation_id.as_deref(), Some("live-ack"));
    let history = harness.load_session(sess_a).await.unwrap();
    assert_eq!(history.iter_events().filter(|e|matches!(&e.payload, agistack_core::agent::session::SessionEventPayload::UserMessage{message_id,..} if message_id=="op-live-ack")).count(),1);
    // 5. Cloud superadmin can subscribe to tenant-a's session while preserving tenant-a ownership.
    let mut ws_sa = RawWsClient::connect(addr, "/api/v1/ws", &key_sa.plaintext_once).await;
    ws_sa
        .send_cmd(&ClientWireCommand::Subscribe {
            session_id: sess_a.into(),
            after_seq: None,
        })
        .await;
    let sa_snap = ws_sa.recv_frame(2000).await.unwrap();
    assert!(matches!(
        sa_snap,
        ServerWireFrame::Projection { ref session_id, .. } if session_id == sess_a
    ));
    let persisted = harness.read_session_header(sess_a).await.unwrap().unwrap();
    assert_eq!(persisted.tenant_id, "tenant-a");

    // 6. Missing `agistack.agent-runtime:read` permission (fresh connection when viewer
    //    lacks `:read`) must be rejected at WS Subscribe before calling snapshot.
    pm.toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, false)
        .await
        .unwrap();
    let mut ws_viewer_no_read =
        RawWsClient::connect(addr, "/api/v1/ws", &key_viewer_a.plaintext_once).await;
    ws_viewer_no_read
        .send_cmd(&ClientWireCommand::Subscribe {
            session_id: sess_a.into(),
            after_seq: None,
        })
        .await;
    let no_read = ws_viewer_no_read.recv_frame(2000).await.unwrap();
    assert!(
        matches!(no_read, ServerWireFrame::Error { ref message, .. } if message.contains("agistack.agent-runtime:read")),
        "expected forbidden (agistack.agent-runtime:read), got {no_read:?}"
    );

    server.abort();
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn real_websocket_rejects_whitespace_padded_and_control_session_ids() {
    let dir = std::env::temp_dir().join(format!("agistack-ws-pad-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("agistack.db");

    let (kernel, pm, harness, _sqlite) = boot_cloud_agent_stack(&dir, &db_path).await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    identity.ensure_tenant("tenant-b", "Tenant B").unwrap();
    let (user_b, _) = identity
        .create_user(
            "b@tb.test",
            "User B",
            "Str0ngPassB!",
            "tenant-b",
            TenantRole::Member,
        )
        .unwrap();
    let (_, key_b) = identity
        .mint_tenant_api_key("tenant-b", &user_b.id, "k-b", TenantRole::Member)
        .unwrap();

    let state = ApiState::new("cloud", kernel.clone(), Arc::clone(&pm), identity)
        .with_require_auth(true)
        .with_jwt_secret(b"0123456789abcdef0123456789abcdef".to_vec());
    let app = build_router(state, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Padded ?session_id= query param must return Error immediately.
    let mut ws_q = RawWsClient::connect(
        addr,
        "/api/v1/ws?session_id=%20ws-pad",
        &key_b.plaintext_once,
    )
    .await;
    let err = ws_q.recv_frame(2000).await.unwrap();
    assert!(
        matches!(err, ServerWireFrame::Error { ref message, .. } if message.contains("session_id")),
        "expected invalid session_id Error on query param, got {err:?}"
    );

    // 2. All WS commands with empty, padded, or control-char session_id must return Error.
    let mut ws = RawWsClient::connect(addr, "/api/v1/ws", &key_b.plaintext_once).await;
    for bad in ["", " ws-pad", "ws-pad ", "ws\npad"] {
        for cmd in [
            ClientWireCommand::Subscribe {
                session_id: bad.into(),
                after_seq: None,
            },
            ClientWireCommand::SendMessage {
                operation_id: None,
                session_id: bad.into(),
                message: "secret".into(),
                preset_id: None,
                attachment_ids: vec![],
            },
            ClientWireCommand::Steer {
                operation_id: None,
                expected_turn: None,
                session_id: bad.into(),
                message: "steer".into(),
            },
            ClientWireCommand::Cancel {
                operation_id: None,
                expected_turn: None,
                session_id: bad.into(),
            },
            ClientWireCommand::ResolveApproval {
                operation_id: None,
                expected_turn: None,
                expected_approval_ms: None,
                session_id: bad.into(),
                call_id: "c1".into(),
                decision: "deny".into(),
                text: None,
            },
        ] {
            ws.send_cmd(&cmd).await;
            let resp = ws.recv_frame(2000).await.unwrap();
            assert!(
                matches!(resp, ServerWireFrame::Error { ref message, .. } if message.contains("session_id")),
                "command {cmd:?} must return session_id Error, got {resp:?}"
            );
        }
    }

    // Zero ghost sessions persisted in SQLite.
    assert!(
        harness.list_session_headers().await.unwrap().is_empty(),
        "invalid WS session_ids must not create any session headers"
    );

    server.abort();
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn two_live_sockets_keep_one_wire_feed_through_stalled_delivery_and_cutover() {
    use agistack_harness::PermissionPreset;
    use agistack_runtime::{EffectStack, PluginFactory, PrincipalContext};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;
    let directory = tempfile::tempdir().unwrap();
    let (kernel, pm, harness, sqlite, factory) =
        super::agent_runtime_tests::boot_cloud_agent_factory(
            directory.path(),
            &directory.path().join("agent.db"),
            false,
        )
        .await;
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let tenant = "tenant-live";
    identity.ensure_tenant(tenant, "Live").unwrap();
    let (user, _) = identity
        .create_user(
            "client@live.test",
            "Client",
            "Str0ngLiveTest!",
            tenant,
            TenantRole::Member,
        )
        .unwrap();
    let (_, key) = identity
        .mint_tenant_api_key(tenant, &user.id, "test-client", TenantRole::Member)
        .unwrap();
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_identity_port(Arc::new(crate::HostIdentity {
        desktop: false,
        identity: Arc::clone(&identity),
    }));
    let sid = "shared-feed";
    harness
        .create_session_header_for_tenant(sid, tenant, None, None, None)
        .await
        .unwrap();
    let state = ApiState::new("cloud", kernel.clone(), pm, identity).with_require_auth(true);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(state, None)).await;
    });
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut client = RawWsClient::connect(
            addr,
            &format!("/api/v1/ws?session_id={sid}"),
            &key.plaintext_once,
        )
        .await;
        assert!(matches!(
            client.recv_frame(2500).await,
            Some(ServerWireFrame::Projection { .. })
        ));
        clients.push(client);
    }
    let effects = EffectStack::new();
    let stalled = Arc::new(Notify::new());
    let signal = stalled.clone();
    let once = Arc::new(AtomicBool::new(true));
    let sequences = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = sequences.clone();
    kernel.events().subscribe(
        "slow-reader",
        "wire.session_event",
        tenant,
        Arc::new(move |env| {
            let sink = sink.clone();
            let once = once.clone();
            let signal = signal.clone();
            Box::pin(async move {
                sink.lock()
                    .unwrap()
                    .push(env.payload["event"]["seq"].as_u64().unwrap());
                if once.swap(false, Ordering::SeqCst) {
                    signal.notify_one();
                    std::future::pending::<()>().await;
                }
            })
        }),
        &effects,
    );

    // Pin the first generation past commit. A discarded draft must not touch
    // the live permission selection or attach a second broadcast consumer.
    harness.set_permission_preset(PermissionPreset::ReadOnly);
    let mut caller = PrincipalContext::system();
    caller.tenant_id = tenant.into();
    let held = kernel
        .events()
        .bind_execution(kernel.scope(), &caller)
        .unwrap();
    let row = AGENT_RUNTIME_PLUGIN_ID;
    let stage = || async {
        let batch = kernel.defer_lifecycle([row].into_iter()).unwrap();
        batch.preserve_executions(row).unwrap();
        batch
            .view()
            .run(async {
                kernel.unload_plugin(row, false).await.unwrap();
                kernel
                    .mount_plugin(factory.build(), None, None)
                    .await
                    .unwrap();
            })
            .await;
        assert_eq!(harness.permission_preset(), PermissionPreset::ReadOnly);
        batch
    };
    stage().await.rollback().await;
    let send = |n: u32| ClientWireCommand::SendMessage {
        operation_id: Some(format!("wire-{n}")),
        session_id: sid.into(),
        message: format!("message {n}"),
        preset_id: None,
        attachment_ids: vec![],
    };
    clients[0].send_cmd(&send(1)).await;
    tokio::time::timeout(Duration::from_secs(3), stalled.notified())
        .await
        .unwrap();
    stage().await.commit().await;
    assert!(kernel.has_retired_executions(row));
    assert_eq!(harness.permission_preset(), PermissionPreset::ReadOnly);
    for turn in [1, 2] {
        if turn == 2 {
            clients[1].send_cmd(&send(2)).await;
        }
        for client in &mut clients {
            tokio::time::timeout(Duration::from_secs(6), async {
                loop {
                    match client.recv_frame(5000).await.expect("socket stalled") {
                        ServerWireFrame::Projection {
                            session_id,
                            snapshot,
                        } => {
                            assert_eq!(session_id, sid);
                            if snapshot.current_turn == turn
                                && snapshot.last_turn_end_reason.is_some()
                            {
                                break;
                            }
                        }
                        ServerWireFrame::Error { operation_id, message, .. } => {
                            let denials: Vec<_>=kernel.permissions().audit_log(256).into_iter().filter(|r| !r.allowed).collect();
                            panic!("unexpected socket error {message}, op={operation_id:?}, denials={denials:?}")
                        }
                        _ => {}
                    }
                }
            })
            .await
            .expect("stream must recover after a stalled subscriber");
        }
    }
    let events = harness.load_session(sid).await.unwrap();
    let expected = events.iter_events().map(|e| e.seq).collect::<Vec<_>>();
    assert!(!expected.is_empty());
    assert_eq!(
        *sequences.lock().unwrap(),
        expected,
        "one publish per event in both generations"
    );
    drop(held);
    effects.dispose().await;
    server.abort();
    kernel.dispose().await;
}

#[path = "agent_model_tests.rs"]
mod model;
