//! Host-side cross-replica device tunnel relay subscriber wiring and tests.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub use agistack_cloud_edge_contracts::{DeviceTunnelRelayPort, RelayedTunnelFrame};

use crate::device_registry::SharedDeviceRegistry;

/// Spawns the background listener task that forwards peer-originated relayed frames
/// into local live device tunnels held by `devices`.
///
/// Frames whose `origin_replica_id` matches `relay.replica_id()` are skipped so a
/// replica never echoes its own published frames back onto local sockets.
pub(crate) fn spawn_relay_subscriber(
    devices: SharedDeviceRegistry,
    relay: Arc<dyn DeviceTunnelRelayPort>,
    mut rx: mpsc::Receiver<RelayedTunnelFrame>,
) -> JoinHandle<()> {
    let local_replica_id = relay.replica_id().to_string();
    tokio::spawn(async move {
        while let Some(relayed) = rx.recv().await {
            if relayed.origin_replica_id == local_replica_id {
                continue;
            }
            devices.deliver_relayed_frame(&local_replica_id, relayed);
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use agistack_cloud_edge_contracts::{
        DeviceKind, DevicePresenceRequest, DeviceStatus, DeviceTunnelFrame,
    };
    use agistack_plugin_sdk::native::{
        PluginHttpBody, PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PrincipalContext,
        RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
    };
    use agistack_runtime::{
        ws_channel_pair, HostKernel, InMemoryScopedStorage, PluginFactory, PluginWsSession,
        ScopedIdentityPort, ScopedWsPort, WsFrame, WsSink, WsStream,
    };
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use tokio::sync::mpsc;
    use tokio::time::timeout;

    use super::*;
    use crate::device_registry::{DeviceRegistry, TunnelDeviceInfo};
    use crate::plugin::CloudEdgeFactory;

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

    struct TestIdentity;

    impl ScopedIdentityPort for TestIdentity {
        fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
            Some(user_principal(tenant, user))
        }
    }

    /// In-memory pub/sub hub simulating PostgreSQL `LISTEN`/`NOTIFY` fan-out:
    /// every published frame is broadcast to ALL active subscribers, including
    /// the originating replica's own subscriber, so self-echo filtering is exercised.
    #[derive(Default)]
    struct InMemoryRelayHub {
        subscribers: Mutex<Vec<(String, mpsc::Sender<RelayedTunnelFrame>)>>,
        published_count: AtomicUsize,
    }

    impl InMemoryRelayHub {
        fn replica(self: &Arc<Self>, replica_id: &str) -> Arc<InMemoryReplicaRelay> {
            Arc::new(InMemoryReplicaRelay {
                replica_id: replica_id.to_string(),
                hub: Arc::clone(self),
            })
        }

        fn published_count(&self) -> usize {
            self.published_count.load(Ordering::SeqCst)
        }

        fn active_subscriber_count(&self, replica_id: &str) -> usize {
            self.subscribers
                .lock()
                .unwrap()
                .iter()
                .filter(|(id, tx)| id == replica_id && !tx.is_closed())
                .count()
        }
    }

    struct InMemoryReplicaRelay {
        replica_id: String,
        hub: Arc<InMemoryRelayHub>,
    }

    #[async_trait]
    impl DeviceTunnelRelayPort for InMemoryReplicaRelay {
        fn replica_id(&self) -> &str {
            &self.replica_id
        }

        async fn publish(
            &self,
            tenant_id: &str,
            user_id: &str,
            target_device_id: &str,
            frame: DeviceTunnelFrame,
        ) -> RuntimeResult<()> {
            self.hub.published_count.fetch_add(1, Ordering::SeqCst);
            let relayed = RelayedTunnelFrame {
                origin_replica_id: self.replica_id.clone(),
                tenant_id: tenant_id.to_string(),
                user_id: user_id.to_string(),
                target_device_id: target_device_id.to_string(),
                frame,
            };
            let senders: Vec<_> = {
                let mut guard = self.hub.subscribers.lock().unwrap();
                guard.retain(|(_, tx)| !tx.is_closed());
                guard.iter().map(|(_, tx)| tx.clone()).collect()
            };
            for tx in senders {
                let _ = tx.send(relayed.clone()).await;
            }
            Ok(())
        }

        async fn subscribe(&self) -> RuntimeResult<mpsc::Receiver<RelayedTunnelFrame>> {
            let (tx, rx) = mpsc::channel(64);
            self.hub
                .subscribers
                .lock()
                .unwrap()
                .push((self.replica_id.clone(), tx));
            Ok(rx)
        }
    }

    fn user_principal(tenant: &str, user: &str) -> PrincipalContext {
        PrincipalContext {
            tenant_id: tenant.into(),
            user_id: user.into(),
            email: format!("{user}@example.com"),
            role: "member".into(),
            permissions: BTreeSet::from(["*".into()]),
            auth_method: "jwt".into(),
        }
    }

    fn desktop_info(id: &str) -> TunnelDeviceInfo {
        TunnelDeviceInfo {
            device_id: id.into(),
            device_name: format!("Device {id}"),
            kind: DeviceKind::Desktop,
            platform: "linux".into(),
            arch: "x86_64".into(),
            app_version: "0.2.6".into(),
            capabilities: vec!["local_agent".into()],
            workspaces: vec![],
        }
    }

    fn http_req(
        method: &str,
        path: &str,
        body: Value,
        principal: PrincipalContext,
    ) -> PluginHttpRequest {
        PluginHttpRequest {
            method: method.into(),
            plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
            relative_path: path.into(),
            full_path: format!("/api/v1/p/{}{}", crate::CLOUD_EDGE_PLUGIN_ID, path),
            query: Default::default(),
            headers: Default::default(),
            body: serde_json::to_vec(&body).unwrap(),
            path_params: Default::default(),
            principal,
            trace_id: String::new(),
        }
    }

    fn body_json(resp: PluginHttpResponse) -> Value {
        match resp.body {
            PluginHttpBody::Bytes(b) => serde_json::from_slice(&b).unwrap(),
            PluginHttpBody::Stream(_) => panic!("expected bytes body"),
        }
    }

    async fn setup_registry_replica(
        storage: Arc<InMemoryScopedStorage>,
        relay: Arc<dyn DeviceTunnelRelayPort>,
    ) -> (HostKernel, SharedDeviceRegistry, JoinHandle<()>) {
        let kernel = HostKernel::new("cloud");
        kernel.attach_storage_port(storage);
        let probe = Arc::new(CaptureHost::default());
        kernel
            .mount_plugin(probe.clone(), None, None)
            .await
            .unwrap();
        let host = probe.0.get().unwrap().clone();
        let rx = relay.subscribe().await.unwrap();
        let devices = Arc::new(DeviceRegistry::new(host).with_tunnel_relay(Arc::clone(&relay)));
        let sub = spawn_relay_subscriber(Arc::clone(&devices), relay, rx);
        (kernel, devices, sub)
    }

    #[tokio::test]
    async fn device_registry_relays_frames_to_peer_replica_holding_live_tunnel() {
        let storage = Arc::new(InMemoryScopedStorage::new());
        let hub = Arc::new(InMemoryRelayHub::default());
        let relay_a: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-a");
        let relay_b: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-b");

        let (kernel_a, devices_a, sub_a) =
            setup_registry_replica(Arc::clone(&storage), Arc::clone(&relay_a)).await;
        let (kernel_b, devices_b, sub_b) =
            setup_registry_replica(Arc::clone(&storage), Arc::clone(&relay_b)).await;

        let alice = user_principal("tenant-a", "alice");
        let (tx_a, mut rx_a) = mpsc::channel(16);
        devices_a
            .register_tunnel_device(&alice, desktop_info("dev-alice-1"), "conn-a1".into(), tx_a)
            .await
            .unwrap();

        // Replica B has no local live tunnel for dev-alice-1, so send_to_device must
        // detect persisted online presence and relay the frame to replica A.
        devices_b
            .send_to_device(
                &alice,
                "dev-alice-1",
                None,
                DeviceTunnelFrame::TaskCancel {
                    task_id: "ctask-from-b".into(),
                },
            )
            .await
            .expect("replica-b must relay frame to replica-a");

        let received = timeout(Duration::from_secs(2), rx_a.recv())
            .await
            .expect("relayed frame must arrive on replica-a")
            .expect("device channel open");
        assert!(
            matches!(received, DeviceTunnelFrame::TaskCancel { ref task_id } if task_id == "ctask-from-b"),
            "unexpected frame: {received:?}"
        );
        assert_eq!(hub.published_count(), 1);

        // Sending directly on replica A uses the local tunnel without publishing via relay.
        devices_a
            .send_to_device(
                &alice,
                "dev-alice-1",
                None,
                DeviceTunnelFrame::TaskSteer {
                    task_id: "ctask-local".into(),
                    message: "continue".into(),
                },
            )
            .await
            .unwrap();
        let local_received = timeout(Duration::from_secs(1), rx_a.recv())
            .await
            .expect("local frame arrives")
            .expect("channel open");
        assert!(matches!(
            local_received,
            DeviceTunnelFrame::TaskSteer { ref task_id, .. } if task_id == "ctask-local"
        ));
        assert_eq!(hub.published_count(), 1);

        // Messages originating from replica-a must NOT be echoed back onto replica-a's tunnel.
        relay_a
            .publish(
                "tenant-a",
                "alice",
                "dev-alice-1",
                DeviceTunnelFrame::TaskCancel {
                    task_id: "ctask-self-echo".into(),
                },
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            rx_a.try_recv().is_err(),
            "replica-a must ignore relayed frames originating from replica-a"
        );

        sub_a.abort();
        sub_b.abort();
        kernel_a.dispose().await;
        kernel_b.dispose().await;
    }

    #[tokio::test]
    async fn send_to_device_rejects_offline_unknown_web_and_other_user_without_relaying() {
        let storage = Arc::new(InMemoryScopedStorage::new());
        let hub = Arc::new(InMemoryRelayHub::default());
        let relay_a: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-a");
        let relay_b: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-b");

        let (kernel_a, devices_a, sub_a) =
            setup_registry_replica(Arc::clone(&storage), relay_a).await;
        let (kernel_b, devices_b, sub_b) =
            setup_registry_replica(Arc::clone(&storage), relay_b).await;

        let alice = user_principal("tenant-a", "alice");
        let bob = user_principal("tenant-a", "bob");
        let alice_other_tenant = user_principal("tenant-b", "alice");

        let (tx_a, _rx_a) = mpsc::channel(8);
        devices_a
            .register_tunnel_device(&alice, desktop_info("dev-alice-1"), "conn-a1".into(), tx_a)
            .await
            .unwrap();
        devices_a
            .record_web_presence(
                &alice,
                DevicePresenceRequest {
                    device_id: "web-tab-1".into(),
                    device_name: "Chrome".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let cancel = || DeviceTunnelFrame::TaskCancel {
            task_id: "ctask-denied".into(),
        };

        // Unknown device, Web browser presence, other user, other tenant, and connection-pinned
        // sends must all fail without publishing to the relay.
        assert!(devices_b
            .send_to_device(&alice, "dev-missing", None, cancel())
            .await
            .is_err());
        assert!(devices_b
            .send_to_device(&alice, "web-tab-1", None, cancel())
            .await
            .is_err());
        assert!(devices_b
            .send_to_device(&bob, "dev-alice-1", None, cancel())
            .await
            .is_err());
        assert!(devices_b
            .send_to_device(&alice_other_tenant, "dev-alice-1", None, cancel())
            .await
            .is_err());
        assert!(devices_b
            .send_to_device(&alice, "dev-alice-1", Some("conn-a1"), cancel())
            .await
            .is_err());
        assert_eq!(hub.published_count(), 0);

        // Once replica-a disconnects the tunnel, persisted presence becomes Offline and
        // replica-b must stop relaying.
        devices_a
            .disconnect_tunnel(&alice, "dev-alice-1", "conn-a1")
            .await;
        assert!(devices_b
            .send_to_device(&alice, "dev-alice-1", None, cancel())
            .await
            .is_err());
        assert_eq!(hub.published_count(), 0);

        sub_a.abort();
        sub_b.abort();
        kernel_a.dispose().await;
        kernel_b.dispose().await;
    }

    #[tokio::test]
    async fn cloud_edge_factory_wires_relay_dispatches_cross_replica_and_aborts_on_dispose() {
        let storage = Arc::new(InMemoryScopedStorage::new());
        let sqlite = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
        let shared_journal = Arc::new(sqlite.journal());
        let hub = Arc::new(InMemoryRelayHub::default());
        let relay_a: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-a");
        let relay_b: Arc<dyn DeviceTunnelRelayPort> = hub.replica("replica-b");

        let boot = |relay: Arc<dyn DeviceTunnelRelayPort>| {
            let storage = Arc::clone(&storage);
            let journal = Arc::clone(&shared_journal);
            async move {
                let kernel = HostKernel::new("cloud");
                kernel.attach_storage_port(storage);
                kernel.attach_journal_port(journal);
                kernel.attach_identity_port(Arc::new(TestIdentity));
                let factory = CloudEdgeFactory::new("cloud").with_tunnel_relay(relay);
                kernel
                    .mount_plugin(factory.build(), None, None)
                    .await
                    .unwrap();
                kernel
            }
        };

        let kernel_a = boot(relay_a).await;
        let kernel_b = boot(relay_b).await;
        assert_eq!(hub.active_subscriber_count("replica-a"), 1);
        assert_eq!(hub.active_subscriber_count("replica-b"), 1);

        let alice = user_principal("tenant-a", "alice");

        // Open reverse WS device tunnel on replica A.
        let matched_ws = kernel_a
            .ws_routes()
            .match_ws(crate::CLOUD_EDGE_PLUGIN_ID, "/device-tunnel")
            .unwrap();
        let ((mut client_sink, mut client_stream), (server_sink, server_stream)) =
            ws_channel_pair(32);
        let ws_task = tokio::spawn((matched_ws.handler)(PluginWsSession {
            plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
            relative_path: "/device-tunnel".into(),
            path_params: Default::default(),
            query: Default::default(),
            principal: alice.clone(),
            stream: Box::new(server_stream),
            sink: Box::new(server_sink),
        }));

        let hello = DeviceTunnelFrame::DeviceHello {
            device_id: "dev-alice-mac".into(),
            device_name: "Alice MacBook".into(),
            kind: DeviceKind::Desktop,
            platform: "macos".into(),
            arch: "aarch64".into(),
            app_version: "0.2.6".into(),
            capabilities: vec!["local_agent".into()],
            workspaces: vec![],
        };
        client_sink
            .send_frame(WsFrame::Text(serde_json::to_string(&hello).unwrap()))
            .await
            .unwrap();
        let ack = timeout(Duration::from_secs(2), client_stream.next_frame())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack, WsFrame::Text(s) if s.contains("hello_ack")));

        // Replica B lists Alice's device as Online via shared storage.
        let list_route = kernel_b
            .routes()
            .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "GET", "/devices")
            .unwrap();
        let list_resp =
            (list_route.handler)(http_req("GET", "/devices", json!({}), alice.clone())).await;
        assert_eq!(list_resp.status, 200);
        let list_json = body_json(list_resp);
        assert_eq!(list_json["devices"].as_array().unwrap().len(), 1);
        assert_eq!(
            list_json["devices"][0]["status"],
            json!(DeviceStatus::Online)
        );

        // Replica B dispatches a task to Alice's device; the TaskDispatch frame arrives
        // on Alice's WS connected to replica A.
        let dispatch_route = kernel_b
            .routes()
            .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "POST", "/tasks")
            .unwrap();
        let dispatch_resp = (dispatch_route.handler)(http_req(
            "POST",
            "/tasks",
            json!({ "device_id": "dev-alice-mac", "prompt": "run remote check" }),
            alice.clone(),
        ))
        .await;
        assert_eq!(dispatch_resp.status, 200);
        let task_id = body_json(dispatch_resp)["task_id"]
            .as_str()
            .unwrap()
            .to_string();

        let dispatched = timeout(Duration::from_secs(2), client_stream.next_frame())
            .await
            .expect("TaskDispatch must relay from replica-b to replica-a")
            .unwrap();
        let WsFrame::Text(dispatched_text) = dispatched else {
            panic!("expected text frame");
        };
        assert!(dispatched_text.contains("run remote check"));
        assert!(dispatched_text.contains(&task_id));

        // Replica B cancels the task; TaskCancel relays to replica A.
        let cancel_path = format!("/tasks/{task_id}/cancel");
        let cancel_route = kernel_b
            .routes()
            .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "POST", &cancel_path)
            .unwrap();
        let mut cancel_req = http_req("POST", &cancel_path, json!({}), alice);
        cancel_req.path_params = cancel_route.path_params;
        let cancel_resp = (cancel_route.handler)(cancel_req).await;
        assert_eq!(cancel_resp.status, 200);

        let cancelled = timeout(Duration::from_secs(2), client_stream.next_frame())
            .await
            .expect("TaskCancel must relay from replica-b to replica-a")
            .unwrap();
        let WsFrame::Text(cancel_text) = cancelled else {
            panic!("expected text frame");
        };
        assert!(cancel_text.contains("task_cancel"));
        assert!(cancel_text.contains(&task_id));

        // Clean shutdown: disposing replica A must abort its relay subscriber task via EffectStack.
        let _ = client_sink.send_frame(WsFrame::Close).await;
        let _ = ws_task.await;
        kernel_a.dispose().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            hub.active_subscriber_count("replica-a"),
            0,
            "disposing plugin must abort background relay subscriber"
        );
        kernel_b.dispose().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(hub.active_subscriber_count("replica-b"), 0);
    }
}
