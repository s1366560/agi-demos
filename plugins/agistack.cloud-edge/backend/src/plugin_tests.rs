use super::*;
use agistack_cloud_edge_contracts::{DeviceKind, DeviceStatus, DispatchedTaskStatus};
use agistack_plugin_sdk::native::{
    PluginHttpBody, PluginHttpRequest, PluginHttpResponse, PrincipalContext,
};
use agistack_runtime::{
    ws_channel_pair, HostKernel, PluginWsSession, ScopedWsPort, WsFrame, WsSink, WsStream,
};
use std::collections::BTreeSet;

fn body_json(resp: PluginHttpResponse) -> Value {
    match resp.body {
        PluginHttpBody::Bytes(b) => serde_json::from_slice(&b).unwrap(),
        PluginHttpBody::Stream(_) => panic!("expected bytes body"),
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

#[tokio::test]
async fn device_registry_isolates_users_and_dispatches_tasks_over_ws_tunnel() {
    let kernel = HostKernel::new("cloud");
    kernel.attach_journal_port(Arc::new(
        agistack_storage_sqlite::SqliteStore::open_in_memory()
            .unwrap()
            .journal(),
    ));
    kernel.attach_identity_port(Arc::new(dispatch_recovery::Identity));
    let factory = CloudEdgeFactory::new("cloud");
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let alice = user_principal("tenant-a", "alice");
    let bob = user_principal("tenant-a", "bob");

    // Open a real duplex WS channel to /device-tunnel as Alice.
    let matched_ws = kernel
        .ws_routes()
        .match_ws(crate::CLOUD_EDGE_PLUGIN_ID, "/device-tunnel")
        .unwrap();
    let ((mut client_sink, mut client_stream), (server_sink, server_stream)) = ws_channel_pair(32);

    let ws_task = tokio::spawn((matched_ws.handler)(PluginWsSession {
        plugin_id: crate::CLOUD_EDGE_PLUGIN_ID.into(),
        relative_path: "/device-tunnel".into(),
        path_params: Default::default(),
        query: Default::default(),
        principal: alice.clone(),
        stream: Box::new(server_stream),
        sink: Box::new(server_sink),
    }));

    // Alice's Desktop sends DeviceHello.
    let hello = agistack_cloud_edge_contracts::DeviceTunnelFrame::DeviceHello {
        device_id: "dev-alice-mac".into(),
        device_name: "Alice MacBook".into(),
        kind: DeviceKind::Desktop,
        platform: "macos".into(),
        arch: "aarch64".into(),
        app_version: "0.2.0".into(),
        capabilities: vec!["local_agent".into()],
        workspaces: vec!["/Users/alice/repo".into()],
    };
    client_sink
        .send_frame(WsFrame::Text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();

    // Expect HelloAck.
    let ack_raw = client_stream.next_frame().await.unwrap();
    assert!(matches!(ack_raw, WsFrame::Text(s) if s.contains("hello_ack")));

    // Goal 3: Alice sees her online device; Bob sees zero devices.
    let list_route = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "GET", "/devices")
        .unwrap();
    let alice_resp =
        (list_route.handler)(http_req("GET", "/devices", json!({}), alice.clone())).await;
    assert_eq!(alice_resp.status, 200);
    let alice_json = body_json(alice_resp);
    assert_eq!(alice_json["devices"].as_array().unwrap().len(), 1);
    assert_eq!(
        alice_json["devices"][0]["status"],
        json!(DeviceStatus::Online)
    );

    let bob_resp = (list_route.handler)(http_req("GET", "/devices", json!({}), bob.clone())).await;
    let bob_json = body_json(bob_resp);
    assert!(bob_json["devices"].as_array().unwrap().is_empty());

    // Goal 2: Bob cannot dispatch to Alice's device; Alice can.
    let dispatch_route = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "POST", "/tasks")
        .unwrap();
    let bob_dispatch = (dispatch_route.handler)(http_req(
        "POST",
        "/tasks",
        json!({ "device_id": "dev-alice-mac", "prompt": "hack" }),
        bob,
    ))
    .await;
    assert_eq!(bob_dispatch.status, 400);

    let alice_dispatch = (dispatch_route.handler)(http_req(
        "POST",
        "/tasks",
        json!({ "device_id": "dev-alice-mac", "prompt": "run cargo test" }),
        alice.clone(),
    ))
    .await;
    assert_eq!(alice_dispatch.status, 200);
    let task_json = body_json(alice_dispatch);
    let task_id = task_json["task_id"].as_str().unwrap().to_string();

    let replay = (dispatch_route.handler)(http_req(
        "POST",
        "/tasks",
        json!({ "device_id": "dev-alice-mac", "prompt": "run cargo test" }),
        alice.clone(),
    ))
    .await;
    assert_eq!(body_json(replay)["task_id"], task_id);

    // Alice's Desktop receives TaskDispatch over the tunnel and replies TaskCompleted.
    let dispatched_raw = client_stream.next_frame().await.unwrap();
    let WsFrame::Text(dispatched_text) = dispatched_raw else {
        panic!("expected text frame");
    };
    assert!(dispatched_text.contains("run cargo test"));

    let done = agistack_cloud_edge_contracts::DeviceTunnelFrame::TaskCompleted {
        task_id: task_id.clone(),
        final_text: "All 42 tests passed".into(),
    };
    client_sink
        .send_frame(WsFrame::Text(serde_json::to_string(&done).unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    // Verify task status updated to Completed.
    let get_task = kernel
        .routes()
        .match_route(
            crate::CLOUD_EDGE_PLUGIN_ID,
            "GET",
            &format!("/tasks/{task_id}"),
        )
        .unwrap();
    let mut req = http_req("GET", &format!("/tasks/{task_id}"), json!({}), alice);
    req.path_params = get_task.path_params;
    let status_resp = (get_task.handler)(req).await;
    assert_eq!(status_resp.status, 200);
    let completed = body_json(status_resp);
    assert_eq!(completed["status"], json!(DispatchedTaskStatus::Completed));
    assert_eq!(completed["final_text"], "All 42 tests passed");

    let _ = client_sink.send_frame(WsFrame::Close).await;
    let _ = ws_task.await;
}

#[tokio::test]
async fn session_execution_target_defaults_to_local_and_switches_to_cloud() {
    let kernel = HostKernel::new("desktop");
    let factory = CloudEdgeFactory::new("desktop");
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let p = PrincipalContext::local_desktop();
    // Default target is Local -> bail hook returns None (proceed locally).
    let env = agistack_runtime::EventEnvelope::new(
        TOPIC_AGENT_EXECUTION_DISPATCH,
        "agistack.agent-runtime",
        &p,
        json!({ "session_id": "s-1", "tenant_id": "default", "message": "hi" }),
    );
    let bailed = kernel.events().request_bail(env).await.unwrap();
    assert!(bailed.is_none());

    // Switch session target to Cloud via PUT /sessions/s-1/target.
    let put = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "PUT", "/sessions/s-1/target")
        .unwrap();
    let mut req = http_req(
        "PUT",
        "/sessions/s-1/target",
        json!({ "mode": "cloud" }),
        p.clone(),
    );
    req.path_params = put.path_params;
    let resp = (put.handler)(req).await;
    assert_eq!(resp.status, 200);

    let get = kernel
        .routes()
        .match_route(crate::CLOUD_EDGE_PLUGIN_ID, "GET", "/sessions/s-1/target")
        .unwrap();
    let mut req = http_req("GET", "/sessions/s-1/target", json!({}), p);
    req.path_params = get.path_params;
    let resp = (get.handler)(req).await;
    let body = body_json(resp);
    assert_eq!(body["target"]["mode"], "cloud");

    // Remote Cloud target MUST reject turn overrides and inline attachments fail-closed.
    for extra in [
        json!({ "session_id": "s-1", "tenant_id": "default", "message": "hi", "has_overrides": true }),
        json!({ "session_id": "s-1", "tenant_id": "default", "message": "hi", "has_inline_attachments": true }),
    ] {
        let env = agistack_runtime::EventEnvelope::new(
            TOPIC_AGENT_EXECUTION_DISPATCH,
            "agistack.agent-runtime",
            &PrincipalContext::local_desktop(),
            extra,
        );
        let err = kernel.events().request_bail(env).await.expect_err(
            "remote cloud session MUST reject overrides/inline_attachments fail-closed",
        );
        assert!(
            err.to_string().contains("unsupported remote request"),
            "expected explicit unsupported remote request error, got: {err}"
        );
    }
}

#[path = "dispatch_recovery_tests.rs"]
mod dispatch_recovery;
