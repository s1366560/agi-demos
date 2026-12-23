//! Security, persistence, SSRF, least-privilege, and Cloud-profile isolation P0 tests
//! for `agistack.cloud-edge` (`F1.4c`, `F1.4d`).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_cloud_edge_contracts::{ConnectCloudRequest, DeviceTunnelFrame};
use agistack_net_guard::NetGuardPolicy;
use agistack_plugin_sdk::native::{PluginHttpRequest, PluginManifestV2, ZeroPrivilegePlugin};
use agistack_runtime::{HostKernel, PluginFactory, PrincipalContext, ScopedSecretPort};
use async_trait::async_trait;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::{header, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::{mpsc, Mutex};

use super::*;
use crate::binding_store::{build_inbound_execution_principal, SECRET_CLOUD_AUTH_TOKEN};
use crate::plugin::CloudEdgeFactory;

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
async fn desktop_binding_persists_across_shutdown_and_auto_restores_while_disconnect_erases() {
    let kernel = HostKernel::new("desktop");
    let secrets = Arc::new(MemSecrets::default());
    kernel.attach_secret_port(secrets.clone());
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let revoked_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let revoked_clone = Arc::clone(&revoked_ids);
    let app = Router::new()
        .route(
            "/api/v1/auth/login",
            post(|| async { Json(json!({ "token": "jwt-short-lived" })) }),
        )
        .route(
            "/api/v1/auth/device-tokens",
            post(|| async {
                Json(json!({
                    "key_id": "devk-1234",
                    "device_id": "dev-x",
                    "prefix": "as_dev_abcd",
                    "token": "as_dev_long_lived_revocable_token",
                    "role": "member"
                }))
            }),
        )
        .route(
            "/api/v1/auth/device-tokens/{id}",
            delete(
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let rev = Arc::clone(&revoked_clone);
                    async move {
                        rev.lock().await.push(id);
                        Json(json!({ "key_id": "devk-1234", "revoked": true }))
                    }
                },
            ),
        )
        .route(
            "/api/v1/auth/me",
            get(|| async {
                Json(json!({
                    "user_id": "usr-alice",
                    "email": "alice@cloud.test",
                    "tenant_id": "acme",
                    "project_id": "default"
                }))
            }),
        )
        .route(
            "/api/v1/ws/ticket",
            post(|| async { Json(json!({ "ticket": "tkt-persist" })) }),
        )
        .route(
            "/api/v1/p/agistack.cloud-edge/ws/device-tunnel",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.recv().await {
                        if let axum::extract::ws::Message::Text(txt) = msg {
                            if let Ok(DeviceTunnelFrame::DeviceHello { device_id, .. }) =
                                serde_json::from_str::<DeviceTunnelFrame>(&txt)
                            {
                                let ack = DeviceTunnelFrame::HelloAck {
                                    device_id,
                                    server_time_ms: 1,
                                };
                                let _ = socket
                                    .send(axum::extract::ws::Message::Text(
                                        serde_json::to_string(&ack).unwrap().into(),
                                    ))
                                    .await;
                            }
                        }
                    }
                })
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client1 = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    client1.set_test_net_policy(Some(loopback_test_policy()));
    client1.init_identity().await.unwrap();
    client1
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: None,
                email: Some("alice@cloud.test".into()),
                password: Some("pass1234".into()),
                device_name: Some("Alice Work Laptop".into()),
            },
        )
        .await
        .unwrap();

    // Verify long-lived revocable `as_dev_` token was stored in vault, NOT the short-lived JWT.
    let stored_tok = host
        .secret_get("default", SECRET_CLOUD_AUTH_TOKEN)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_tok, "as_dev_long_lived_revocable_token");

    // Clean shutdown MUST preserve persisted binding & secret!
    client1.shutdown().await;
    assert!(host
        .secret_get("default", SECRET_CLOUD_AUTH_TOKEN)
        .await
        .unwrap()
        .is_some());

    // Brand-new client instance simulates Desktop restart -> restore_binding auto-reconnects!
    let client2 = Arc::new(CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap());
    client2.set_test_net_policy(Some(loopback_test_policy()));
    // Simulate a signed installation that persisted only its binding.
    host.storage_delete("default", STORAGE_DEVICE_ID)
        .await
        .unwrap();
    client2.init_identity().await.unwrap();
    assert_eq!(client2.device_id(), client1.device_id());
    assert_eq!(
        host.storage_get("default", STORAGE_DEVICE_ID)
            .await
            .unwrap(),
        Some(json!(client1.device_id()))
    );
    client2.restore_binding().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !client2.status().connected {
        assert!(
            tokio::time::Instant::now() < deadline,
            "restored binding must auto-connect tunnel (state={})",
            client2.status().tunnel_state
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(client2.status().device_name, "Alice Work Laptop");
    assert_eq!(
        client2.status().user_email.as_deref(),
        Some("alice@cloud.test")
    );

    // Explicit disconnect MUST erase persisted binding/secret and best-effort revoke Cloud token!
    client2.disconnect().await;
    assert!(host
        .secret_get("default", SECRET_CLOUD_AUTH_TOKEN)
        .await
        .unwrap()
        .is_none());
    assert_eq!(revoked_ids.lock().await.as_slice(), &["devk-1234"]);

    let client3 = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    client3.set_test_net_policy(Some(loopback_test_policy()));
    client3.restore_binding().await;
    assert_eq!(client3.status().tunnel_state, "disconnected");
    assert!(client3.status().cloud_url.is_empty());

    kernel.dispose().await;
}

#[tokio::test]
async fn invalid_identity_or_another_account_cannot_generate_a_replacement_device() {
    use crate::binding_store::STORAGE_CLOUD_BINDING;
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap();
    let client = CloudEdgeClient::new(host.clone(), "desktop".into()).unwrap();
    let url = "https://cloud.example.test";
    let device = "dev-123456789abc";
    for scope in [
        json!([url, null, "another", "user", device]),
        json!([url, null, "tenant", "another", device]),
        json!(["https://other.example.test", null, "tenant", "user", device]),
        json!([url, null, "tenant", "user", "web-browser"]),
        json!([url, null, "tenant", "user"]),
    ] {
        let metadata = json!({
            "cloud_url":url, "device_name":"test", "tenant_id":"tenant", "user_id":"user",
            "owner_tenant_id":"default", "owner_user_id":"local", "scope":scope.to_string(),
        });
        host.storage_set("default", STORAGE_CLOUD_BINDING, metadata)
            .await
            .unwrap();
        assert!(client.init_identity().await.is_err());
        assert!(host
            .storage_get("default", STORAGE_DEVICE_ID)
            .await
            .unwrap()
            .is_none());
    }
    host.storage_delete("default", STORAGE_CLOUD_BINDING)
        .await
        .unwrap();
    host.storage_set("default", STORAGE_DEVICE_ID, json!(""))
        .await
        .unwrap();
    assert!(client.init_identity().await.is_err());
    assert_eq!(
        host.storage_get("default", STORAGE_DEVICE_ID)
            .await
            .unwrap(),
        Some(json!(""))
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn connect_rejects_ssrf_metadata_and_loopback_when_strict_and_redirects() {
    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let client = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    client.set_test_net_policy(Some(NetGuardPolicy::strict()));

    for bad_url in [
        "http://169.254.169.254",
        "http://metadata.google.internal",
        "http://127.0.0.1:8000",
    ] {
        let err = client
            .connect(
                &PrincipalContext::local_desktop(),
                ConnectCloudRequest {
                    cloud_url: bad_url.into(),
                    token: Some("tok".into()),
                    email: None,
                    password: None,
                    device_name: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("SSRF_DENIED"),
            "expected SSRF_DENIED for '{bad_url}', got: {err}"
        );
    }

    // Even under loopback-allowed policy, HTTP 302 redirects MUST NOT be followed!
    let target_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&target_hits);
    let app = Router::new()
        .route(
            "/api/v1/auth/me",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/internal-secret")]) }),
        )
        .route(
            "/internal-secret",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "user_id": "leaked", "tenant_id": "leaked" }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    client.set_test_net_policy(Some(loopback_test_policy()));
    let redir_err = client
        .connect(
            &PrincipalContext::local_desktop(),
            ConnectCloudRequest {
                cloud_url: format!("http://{addr}"),
                token: Some("tok".into()),
                email: None,
                password: None,
                device_name: None,
            },
        )
        .await
        .unwrap_err();
    assert!(redir_err.to_string().contains("302") || redir_err.to_string().contains("rejected"));
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    kernel.dispose().await;
}

#[tokio::test]
async fn inbound_device_tool_uses_least_privilege_principal_never_local_desktop() {
    let kernel = HostKernel::new("desktop");

    #[derive(Default)]
    struct ToolBridgeHost(std::sync::OnceLock<ScopedHostApi>);

    #[async_trait]
    impl ZeroPrivilegePlugin for ToolBridgeHost {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = crate::manifest();
            m.permissions
                .required
                .push("event:request:tools.invoke.demo_tool".into());
            m
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            self.0.get_or_init(|| host.clone());
            Ok(())
        }
    }

    let probe = Arc::new(ToolBridgeHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();

    let observed: Arc<Mutex<Option<(String, PrincipalContext)>>> = Arc::new(Mutex::new(None));
    let obs_clone = Arc::clone(&observed);
    let effects = agistack_runtime::EffectStack::new();
    kernel
        .events()
        .handle(
            "agistack.demo-tools",
            "tools.invoke.demo_tool",
            Arc::new(move |env| {
                let obs = Arc::clone(&obs_clone);
                Box::pin(async move {
                    *obs.lock().await = Some((env.caller_auth_method.clone(), env.to_principal()));
                    Ok(json!({ "output": "ran safely" }))
                })
            }),
            &effects,
        )
        .unwrap();

    let client = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: "https://cloud.example".into(),
        token: "as_dev_abc".into(),
        user_id: "alice".into(),
        owner: ("tenant-a".into(), "local-owner".into()),
        owner_role: "superadmin".into(),
        owner_permissions: BTreeSet::from(["*".into()]),
        scope: "scope-priv".into(),
        user_email: Some("alice@example.com".into()),
        tenant_id: Some("tenant-a".into()),
        device_token_key_id: None,
        auth_required: false,
    });

    let p = build_inbound_execution_principal(client.binding.read().unwrap().as_ref());
    assert_eq!(p.auth_method, "device_tunnel");
    assert_eq!(p.role, "member");
    assert!(!p.is_platform_superadmin());
    assert!(!p.permissions.contains("*"));
    assert!(!p.permissions.iter().any(|perm| perm.starts_with("host:")));

    let (tx, mut rx) = mpsc::channel(4);
    client
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::ToolInvokeRequest {
                request_id: "req-least-priv".into(),
                tool_name: "demo_tool".into(),
                arguments: json!({ "echo": "hi" }),
            },
            tx,
            "scope-priv",
        )
        .await;
    let reply = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        reply,
        DeviceTunnelFrame::ToolInvokeResult { ok: true, .. }
    ));

    let (caller_auth_method, captured) = observed
        .lock()
        .await
        .clone()
        .expect("tool invocation must capture inbound principal");
    assert_eq!(caller_auth_method, "device_tunnel");
    assert_ne!(caller_auth_method, "local_ipc");
    assert_eq!(captured.role, "member");
    assert!(!captured.is_platform_superadmin());
    assert!(!captured.permissions.contains("*"));
    assert!(!captured
        .permissions
        .iter()
        .any(|perm| perm.starts_with("host:")));

    effects.dispose_sync();
    kernel.dispose().await;
}

#[tokio::test]
async fn cloud_profile_rejects_outbound_connect_and_allows_cross_tenant_status() {
    let kernel = HostKernel::new("cloud");
    let factory = CloudEdgeFactory::new("cloud");
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let make_principal = |tenant: &str, user: &str| PrincipalContext {
        tenant_id: tenant.into(),
        user_id: user.into(),
        email: format!("{user}@{tenant}.test"),
        role: "member".into(),
        permissions: BTreeSet::from(["*".into()]),
        auth_method: "jwt".into(),
    };
    let alice = make_principal("tenant-a", "alice");
    let bob = make_principal("tenant-b", "bob");

    let connect_route = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "POST", "/cloud/connect")
        .unwrap();
    let connect_resp = (connect_route.handler)(PluginHttpRequest {
        method: "POST".into(),
        plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
        relative_path: "/cloud/connect".into(),
        full_path: "/api/v1/p/agistack.cloud-edge/cloud/connect".into(),
        query: Default::default(),
        headers: Default::default(),
        body: serde_json::to_vec(&json!({ "cloud_url": "http://127.0.0.1:9999", "token": "t" }))
            .unwrap(),
        path_params: Default::default(),
        principal: alice.clone(),
        trace_id: String::new(),
    })
    .await;
    assert_eq!(connect_resp.status, 403);

    let disconnect_route = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "POST", "/cloud/disconnect")
        .unwrap();
    let disconnect_resp = (disconnect_route.handler)(PluginHttpRequest {
        method: "POST".into(),
        plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
        relative_path: "/cloud/disconnect".into(),
        full_path: "/api/v1/p/agistack.cloud-edge/cloud/disconnect".into(),
        query: Default::default(),
        headers: Default::default(),
        body: Vec::new(),
        path_params: Default::default(),
        principal: alice.clone(),
        trace_id: String::new(),
    })
    .await;
    assert_eq!(disconnect_resp.status, 403);

    for path in ["/status", "/cloud/status"] {
        let route = kernel
            .routes()
            .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "GET", path)
            .unwrap();
        for p in [alice.clone(), bob.clone()] {
            let resp = (route.handler)(PluginHttpRequest {
                method: "GET".into(),
                plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
                relative_path: path.into(),
                full_path: format!("/api/v1/p/{}{path}", crate::CLOUD_EDGE_PLUGIN_ID),
                query: Default::default(),
                headers: Default::default(),
                body: Vec::new(),
                path_params: Default::default(),
                principal: p,
                trace_id: String::new(),
            })
            .await;
            assert_eq!(resp.status, 200);
            let bytes = match resp.body {
                agistack_plugin_sdk::native::PluginHttpBody::Bytes(b) => b,
                agistack_plugin_sdk::native::PluginHttpBody::Stream(_) => {
                    panic!("expected buffered bytes body")
                }
            };
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                body["tunnel_state"], "server_mode",
                "cloud profile {path} must report server_mode"
            );
            assert_eq!(body["connected"], false);
        }
    }

    kernel.dispose().await;
}

#[tokio::test]
async fn inbound_task_commands_share_the_restricted_tunnel_identity() {
    use agistack_harness::event_contracts::TOPIC_AGENT_CMD_STEER;

    let kernel = HostKernel::new("desktop");
    let probe = Arc::new(CaptureHost::default());
    kernel
        .mount_plugin(probe.clone(), None, None)
        .await
        .unwrap();
    let host = probe.0.get().unwrap().clone();
    let client = Arc::new(CloudEdgeClient::new(host, "desktop".into()).unwrap());
    *client.binding.write().unwrap() = Some(CloudBinding {
        cloud_url: "https://cloud.example".into(),
        token: "test-only".into(),
        user_id: "remote".into(),
        owner: ("default".into(), "local-owner".into()),
        owner_role: "owner".into(),
        owner_permissions: BTreeSet::from(["*".into()]),
        scope: "scope".into(),
        user_email: None,
        tenant_id: None,
        device_token_key_id: None,
        auth_required: false,
    });
    let effects = agistack_runtime::EffectStack::new();
    let (events, mut observed) = mpsc::unbounded_channel();
    let cancelled = Arc::new(tokio::sync::Notify::new());
    for topic in [
        TOPIC_AGENT_CMD_SEND,
        TOPIC_AGENT_CMD_STEER,
        TOPIC_AGENT_CMD_CANCEL,
    ] {
        let events = events.clone();
        let cancelled = cancelled.clone();
        kernel
            .events()
            .handle(
                "agistack.agent-runtime",
                topic,
                Arc::new(move |env| {
                    let cancelled = cancelled.clone();
                    let query = env.payload["query_only"] == true;
                    events.send((topic, query, env.clone())).unwrap();
                    Box::pin(async move {
                        if topic == TOPIC_AGENT_CMD_SEND && !query {
                            cancelled.notified().await;
                        } else if topic == TOPIC_AGENT_CMD_CANCEL {
                            cancelled.notify_one();
                        }
                        Ok(json!({
                            "session_id":env.payload["session_id"],
                            "operation_id":env.payload["operation_id"],
                            "status": if query {"running"} else {"cancelled"},
                        }))
                    })
                }),
                &effects,
            )
            .unwrap();
    }
    let (tx, mut rx) = mpsc::channel(8);
    client
        .start_device_task("scope", "work".into(), "execute".into(), None, tx.clone())
        .await;
    assert!(matches!(
        rx.recv().await,
        Some(DeviceTunnelFrame::TaskAck { .. })
    ));
    let next = |rx: &mut mpsc::UnboundedReceiver<_>| rx.try_recv().unwrap();
    let send = tokio::time::timeout(Duration::from_secs(3), observed.recv())
        .await
        .unwrap()
        .unwrap();
    client
        .handle_incoming_tunnel_frame(
            DeviceTunnelFrame::TaskSteer {
                task_id: "work".into(),
                message: "steer".into(),
            },
            tx.clone(),
            "scope",
        )
        .await;
    client.cancel_device_task("scope", "work", tx).await;
    let commands = [
        send,
        next(&mut observed),
        next(&mut observed),
        next(&mut observed),
    ];
    assert_eq!(
        commands
            .each_ref()
            .map(|(topic, query, _)| (*topic, *query)),
        [
            (TOPIC_AGENT_CMD_SEND, false),
            (TOPIC_AGENT_CMD_STEER, false),
            (TOPIC_AGENT_CMD_SEND, true),
            (TOPIC_AGENT_CMD_CANCEL, false)
        ]
    );
    for (_, _, event) in commands {
        assert_eq!(event.caller_auth_method, "device_tunnel");
        assert_eq!(event.caller_role, "member");
        assert!(!event.caller_superadmin);
        assert_eq!(event.tenant_id, "default");
        assert_eq!(event.user_id, "local-owner");
    }
    kernel.dispose().await;
}
