use super::*;
use crate::CLOUD_EDGE_PLUGIN_ID as ID;
use agistack_runtime::{ChannelWsSink, ChannelWsStream, ScopedIdentityPort, ScopedJournalPort};
use tokio::time::{timeout, Duration};

pub(super) struct Identity;
impl ScopedIdentityPort for Identity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        Some(user_principal(tenant, user))
    }
}

async fn boot(port: Arc<dyn ScopedJournalPort>) -> HostKernel {
    let kernel = HostKernel::new("cloud");
    kernel.attach_journal_port(port);
    kernel.attach_identity_port(Arc::new(Identity));
    kernel
        .mount_plugin(CloudEdgeFactory::new("cloud").build(), None, None)
        .await
        .unwrap();
    kernel
}

async fn tunnel(
    kernel: &HostKernel,
    p: &PrincipalContext,
    device: &str,
) -> (ChannelWsSink, ChannelWsStream) {
    let route = kernel.ws_routes().match_ws(ID, "/device-tunnel").unwrap();
    let ((mut tx, mut rx), (sink, stream)) = ws_channel_pair(16);
    tokio::spawn((route.handler)(PluginWsSession {
        plugin_id: ID.into(),
        relative_path: "/device-tunnel".into(),
        path_params: Default::default(),
        query: Default::default(),
        principal: p.clone(),
        stream: Box::new(stream),
        sink: Box::new(sink),
    }));
    tx.send_frame(WsFrame::Text(json!({
        "type":"device_hello","device_id":device,"device_name":device,"kind":"desktop",
        "platform":"linux","arch":"x86_64","app_version":"test","capabilities":["local_agent","task_receipts_v1"],"workspaces":[]
    }).to_string())).await.unwrap();
    let ack = timeout(Duration::from_secs(3), rx.next_frame())
        .await
        .unwrap();
    assert!(matches!(ack, Some(WsFrame::Text(s)) if s.contains("hello_ack")));
    (tx, rx)
}

async fn request(
    kernel: &HostKernel,
    p: &PrincipalContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let method = if body.is_null() { "GET" } else { "POST" };
    let route = kernel.routes().match_route(ID, method, path).unwrap();
    let mut req = http_req(method, path, body, p.clone());
    req.path_params = route.path_params;
    let reply = (route.handler)(req).await;
    (reply.status, body_json(reply))
}

async fn check(port: Arc<dyn ScopedJournalPort>) {
    let alice = user_principal(&uuid::Uuid::new_v4().to_string(), "alice");
    let a = boot(port.clone()).await;
    let b = boot(port.clone()).await;
    let (_a_tx, mut a_rx) = tunnel(&a, &alice, "node").await;
    let (_b_tx, mut b_rx) = tunnel(&b, &alice, "node").await;
    let body = json!({"device_id":"node","idempotency_key":"first","prompt":"one write"});
    let (x, y) = tokio::join!(
        request(&a, &alice, "/tasks", body.clone()),
        request(&b, &alice, "/tasks", body.clone())
    );
    assert_eq!(x.0, 200, "{x:?}");
    assert_eq!(y.0, 200, "{y:?}");
    let id = x.1["task_id"].as_str().unwrap();
    assert_eq!(y.1["task_id"], id);
    let sent = |frame: Option<WsFrame>| matches!(frame,Some(WsFrame::Text(s)) if s.contains(id)&&s.contains("task_dispatch"));
    let (first, second) = tokio::join!(
        timeout(Duration::from_millis(100), a_rx.next_frame()),
        timeout(Duration::from_millis(100), b_rx.next_frame())
    );
    assert_eq!(
        usize::from(sent(first.ok().flatten())) + usize::from(sent(second.ok().flatten())),
        1,
        "only one device write may start"
    );
    // Both HTTP responses and the device acknowledgement are lost. A fresh
    // process must be able to accept the terminal frame without re-dispatch.
    a.dispose().await;
    b.dispose().await;
    let c = boot(port.clone()).await;
    let path = format!("/tasks/{id}");
    let (mut tx, mut rx) = tunnel(&c, &alice, "node").await;
    let query = timeout(Duration::from_secs(3), rx.next_frame())
        .await
        .unwrap();
    assert!(
        matches!(query,Some(WsFrame::Text(s)) if s.contains("task_receipt_query") && s.contains(id))
    );
    let (mut other, mut other_rx) = tunnel(&c, &alice, "other").await;
    let (code, saved) = request(&c, &alice, &path, Value::Null).await;
    assert_eq!((code, saved["status"].as_str()), (200, Some("dispatched")));
    assert_eq!(
        request(&c, &alice, "/tasks", body.clone()).await.1["task_id"],
        id
    );
    let mut conflict = body.clone();
    conflict["prompt"] = json!("different");
    assert_ne!(request(&c, &alice, "/tasks", conflict).await.0, 200);
    assert!(timeout(Duration::from_millis(100), rx.next_frame())
        .await
        .is_err());
    let bob = user_principal(&alice.tenant_id, "bob");
    assert_eq!(request(&c, &bob, &path, Value::Null).await.0, 404);
    other
        .send_frame(WsFrame::Text(
            json!({"type":"task_completed","task_id":id,"final_text":"forged"}).to_string(),
        ))
        .await
        .unwrap();
    other
        .send_frame(WsFrame::Text(
            json!({"type":"heartbeat","device_id":"other","active_tasks":0,"ts_ms":1}).to_string(),
        ))
        .await
        .unwrap();
    let pulse = timeout(Duration::from_secs(5), other_rx.next_frame())
        .await
        .unwrap();
    assert!(matches!(pulse,Some(WsFrame::Text(s)) if s.contains("heartbeat_ack")));
    let ack = json!({"type":"task_ack","task_id":id,"remote_session_id":"remote-id"});
    tx.send_frame(WsFrame::Text(ack.to_string())).await.unwrap();
    let d = boot(port).await;
    timeout(Duration::from_secs(5), async {
        loop {
            let r = request(&d, &alice, &path, Value::Null).await.1;
            if r["status"] == "running" {
                assert!(r["final_text"].is_null());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for remote in ["wrong-id", "remote-id"] {
        tx.send_frame(WsFrame::Text(
            json!({"type":"task_paused","task_id":id,"remote_session_id":remote,"code":"SUPERVISOR_UNAVAILABLE"}).to_string()
        )).await.unwrap();
        tx.send_frame(WsFrame::Text(
            json!({"type":"heartbeat","device_id":"node","active_tasks":0,"ts_ms":1}).to_string(),
        ))
        .await
        .unwrap();
        let pulse = timeout(Duration::from_secs(5), rx.next_frame())
            .await
            .unwrap();
        assert!(matches!(pulse,Some(WsFrame::Text(s)) if s.contains("heartbeat_ack")));
        // Each heartbeat on a receipts-v1 tunnel also queues a read-only
        // lookup while a task is outstanding. It must never enqueue a write.
        let query = timeout(Duration::from_secs(5), rx.next_frame())
            .await
            .unwrap();
        assert!(
            matches!(query,Some(WsFrame::Text(s)) if s.contains("task_receipt_query") && s.contains(id))
        );
        let paused = request(&d, &alice, &path, Value::Null).await.1;
        if remote == "wrong-id" {
            assert_eq!(paused["status"], "running");
        } else {
            assert_eq!(paused["status"], "waiting_intervention");
            assert_eq!(paused["error"], "SUPERVISOR_UNAVAILABLE");
            assert_eq!(paused["remote_session_id"], remote);
            assert!(paused["final_text"].is_null());
        }
    }
    tx.send_frame(WsFrame::Text(
        json!({"type":"task_completed","task_id":id,"final_text":"done"}).to_string(),
    ))
    .await
    .unwrap();
    tx.send_frame(WsFrame::Text(ack.to_string())).await.unwrap();
    tx.send_frame(WsFrame::Text(
        json!({"type":"task_failed","task_id":id,"error":"late"}).to_string(),
    ))
    .await
    .unwrap();
    tx.send_frame(WsFrame::Text(
        json!({"type":"heartbeat","device_id":"node","active_tasks":0,"ts_ms":1}).to_string(),
    ))
    .await
    .unwrap();
    let pulse = timeout(Duration::from_secs(5), rx.next_frame())
        .await
        .unwrap();
    assert!(matches!(pulse,Some(WsFrame::Text(s)) if s.contains("heartbeat_ack")));
    let settled = request(&d, &alice, "/tasks", body).await.1;
    assert_eq!(settled["status"], "completed");
    assert_eq!(settled["final_text"], "done");
    assert_eq!(settled["remote_session_id"], "remote-id");
    let list = request(&d, &alice, "/tasks", Value::Null).await.1;
    assert_eq!(list["tasks"], json!([settled]));
    c.dispose().await;
    d.dispose().await;
}

#[tokio::test]
async fn one_tunnel_dispatch_across_hosts_and_lost_ack() {
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    check(Arc::new(store.journal())).await;
}

#[tokio::test]
#[ignore = "requires an isolated AGISTACK_EDGE_TEST_DATABASE_URL"]
async fn postgres_tunnel_handoff_deduplicates_dispatch_and_reconciles_remote_completion() {
    let url = std::env::var("AGISTACK_EDGE_TEST_DATABASE_URL").unwrap();
    let pg = agistack_storage_pg::PgStore::connect(&url, 8)
        .await
        .unwrap();
    pg.migrate().await.unwrap();
    check(Arc::new(pg.journal())).await;
}

#[tokio::test]
#[ignore = "requires an isolated AGISTACK_EDGE_TEST_DATABASE_URL"]
async fn postgres_target_does_not_fall_back_to_local_after_host_handoff() {
    let url = std::env::var("AGISTACK_EDGE_TEST_DATABASE_URL").unwrap();
    let pg = agistack_storage_pg::PgStore::connect(&url, 8)
        .await
        .unwrap();
    pg.migrate().await.unwrap();
    let alice = user_principal(&uuid::Uuid::new_v4().to_string(), "alice");
    let a = boot(Arc::new(pg.journal())).await;
    let path = "/sessions/work/target";
    let route = a.routes().match_route(ID, "PUT", path).unwrap();
    let mut req = http_req("PUT", path, json!({"mode":"cloud"}), alice.clone());
    req.path_params = route.path_params;
    assert_eq!((route.handler)(req).await.status, 200);
    a.dispose().await;
    let b = boot(Arc::new(pg.journal())).await;
    let env = agistack_runtime::EventEnvelope::new(
        TOPIC_AGENT_EXECUTION_DISPATCH,
        "agistack.agent-runtime",
        &alice,
        json!({"session_id":"work","tenant_id":alice.tenant_id,"message":"one write"}),
    );
    let err = b
        .events()
        .request_bail(env)
        .await
        .expect_err("a disconnected proxy must not fall through to local execution");
    assert!(err.to_string().contains("not connected"), "{err}");
    assert_eq!(
        request(&b, &alice, path, Value::Null).await.1["target"]["mode"],
        "cloud"
    );
    let bob = user_principal(&alice.tenant_id, "bob");
    assert_eq!(
        request(&b, &bob, path, Value::Null).await.1["target"]["mode"],
        "local"
    );
    b.dispose().await;
}

#[tokio::test]
async fn browser_presence_cannot_replace_a_desktop_or_advertise_execution() {
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let host = boot(Arc::new(store.journal())).await;
    let owner = user_principal("tenant", "alice");
    let (_tx, _rx) = tunnel(&host, &owner, "desktop").await;
    let presence = |id: &str| {
        json!({
            "device_id":id,"device_name":"Browser","kind":"desktop",
            "capabilities":["local_agent"],"workspaces":["private"]
        })
    };
    for id in ["desktop", "web-../x", "web-", " "] {
        assert_eq!(
            request(&host, &owner, "/devices/presence", presence(id))
                .await
                .0,
            400
        );
    }
    let (code, web) = request(&host, &owner, "/devices/presence", presence("web-123")).await;
    assert_eq!(code, 200);
    assert_eq!(web["kind"], "web");
    assert_eq!(web["capabilities"], json!([]));
    assert_eq!(web["workspaces"], json!([]));
    let (_, list) = request(&host, &owner, "/devices", Value::Null).await;
    assert_eq!(list["devices"].as_array().unwrap().len(), 2);
    assert_eq!(list["devices"][0]["device_name"], "desktop");
    assert_ne!(
        request(
            &host,
            &owner,
            "/tasks",
            json!({"device_id":"web-123","prompt":"no"})
        )
        .await
        .0,
        200
    );
    host.dispose().await;
}

#[tokio::test]
async fn replacement_closes_the_previous_socket_and_fences_repeated_hellos() {
    let store = agistack_storage_sqlite::SqliteStore::open_in_memory().unwrap();
    let host = boot(Arc::new(store.journal())).await;
    let owner = user_principal("tenant", "alice");
    let (_old, mut old_rx) = tunnel(&host, &owner, "mac").await;
    let (mut tx, mut rx) = tunnel(&host, &owner, "mac").await;
    assert!(matches!(
        timeout(Duration::from_secs(1), old_rx.next_frame()).await,
        Ok(None | Some(WsFrame::Close))
    ));
    let (_, list) = request(&host, &owner, "/devices", Value::Null).await;
    assert_eq!(list["devices"][0]["status"], "online");
    tx.send_frame(WsFrame::Text(json!({
        "type":"device_hello","device_id":"different","device_name":"renamed","kind":"desktop",
        "platform":"linux","arch":"x86_64","app_version":"test","capabilities":[],"workspaces":[]
    }).to_string())).await.unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(1), rx.next_frame()).await,
        Ok(None | Some(WsFrame::Close))
    ));
    let (_, list) = request(&host, &owner, "/devices", Value::Null).await;
    assert_eq!(list["devices"].as_array().unwrap().len(), 1);
    assert_eq!(list["devices"][0]["status"], "offline");
    host.dispose().await;
}
