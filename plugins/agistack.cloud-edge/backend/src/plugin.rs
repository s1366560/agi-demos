//! `agistack.cloud-edge` host-backed zero-privilege plugin implementation.

use std::sync::Arc;

use agistack_cloud_edge_contracts::{
    ConnectCloudRequest, DevicePresenceRequest, DispatchTaskRequest, ExecutionTarget,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RouteAuthMode,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::cloud_client::{CloudEdgeClient, SharedCloudEdgeClient};
use crate::device_registry::{DeviceRegistry, SharedDeviceRegistry};
use crate::task_dispatcher::{SharedTaskDispatcher, TaskDispatcher};
use crate::tunnel_server::handle_device_tunnel;

fn json_err(status: u16, msg: impl Into<String>) -> PluginHttpResponse {
    PluginHttpResponse::json(status, &json!({ "error": msg.into() }))
}

/// Factory wired into `apps/host` as guest service `"cloud-edge"`.
pub struct CloudEdgeFactory {
    runtime_profile: String,
}

impl CloudEdgeFactory {
    pub fn new(runtime_profile: impl Into<String>) -> Self {
        Self {
            runtime_profile: runtime_profile.into(),
        }
    }
}

impl PluginFactory for CloudEdgeFactory {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(CloudEdgePlugin::new(self.runtime_profile.clone()))
    }
}

pub struct CloudEdgePlugin {
    runtime_profile: String,
}

impl CloudEdgePlugin {
    pub fn new(runtime_profile: String) -> Self {
        Self { runtime_profile }
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for CloudEdgePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let devices: SharedDeviceRegistry = Arc::new(DeviceRegistry::new(host.clone()));
        let tasks: SharedTaskDispatcher =
            Arc::new(TaskDispatcher::new(host.clone(), Arc::clone(&devices)));
        let client: SharedCloudEdgeClient = Arc::new(CloudEdgeClient::new(
            host.clone(),
            self.runtime_profile.clone(),
        ));
        client.init_identity().await;

        let initial_settings = host.settings_get();
        if let Some(allow) = initial_settings
            .get("allow_remote_dispatch")
            .and_then(Value::as_bool)
        {
            client.set_allow_remote_dispatch(allow);
        }
        let ttl_secs = initial_settings
            .get("heartbeat_ttl_secs")
            .and_then(Value::as_u64)
            .unwrap_or(45)
            .clamp(15, 600);

        // Background stale device reaper (aborted cleanly when plugin disposes).
        let reaper_devices = Arc::clone(&devices);
        let reaper_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                let _ = reaper_devices.reap_stale(ttl_secs).await;
            }
        });
        let client_dispose = Arc::clone(&client);
        host.on_dispose_async(move || async move {
            reaper_task.abort();
            let _ = client_dispose.disconnect().await;
        });

        // React to runtime settings updates (e.g. allow_remote_dispatch toggle).
        {
            let c = Arc::clone(&client);
            host.on_settings_change(move |val| {
                if let Some(allow) = val.get("allow_remote_dispatch").and_then(Value::as_bool) {
                    c.set_allow_remote_dispatch(allow);
                }
            });
        }

        // ---- Goal 1: Bail hooks for Local vs. Cloud / Device execution routing ----
        {
            let c = Arc::clone(&client);
            host.events_handle_bail(
                TOPIC_AGENT_EXECUTION_DISPATCH,
                50,
                Arc::new(move |env: agistack_plugin_sdk::native::EventEnvelope| {
                    let c = Arc::clone(&c);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tenant_id = env
                            .payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.tenant_id);
                        let target = c.get_session_target(tenant_id, sid).await;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let delegated = c
                            .proxy_turn_to_cloud(&env.to_principal(), sid, &target, msg, preset)
                            .await?;
                        Ok(Some(delegated))
                    })
                }),
            )?;
        }
        {
            let c = Arc::clone(&client);
            host.events_handle_bail(
                TOPIC_AGENT_EXECUTION_CONTROL,
                50,
                Arc::new(move |env: agistack_plugin_sdk::native::EventEnvelope| {
                    let c = Arc::clone(&c);
                    Box::pin(async move {
                        let sid = env
                            .payload
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tenant_id = env
                            .payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.tenant_id);
                        let target = c.get_session_target(tenant_id, sid).await;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let action = env
                            .payload
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let message = env.payload.get("message").and_then(Value::as_str);
                        let res = c.proxy_control_to_cloud(sid, action, message).await?;
                        Ok(Some(res))
                    })
                }),
            )?;
        }

        // ---- Goal 2 & 3: Agent-First tools (list_user_devices, dispatch_device_task) ----
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            50,
            Arc::new(move |mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.extend(TaskDispatcher::tool_definitions());
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        {
            let d = Arc::clone(&devices);
            host.events_handle(
                "tools.invoke.list_user_devices",
                Arc::new(move |env| {
                    let d = Arc::clone(&d);
                    Box::pin(async move {
                        let list = d.list_for_principal(&env.to_principal()).await?;
                        let out = serde_json::to_string_pretty(&json!({ "devices": list }))
                            .unwrap_or_else(|_| "[]".into());
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.events_handle(
                "tools.invoke.dispatch_device_task",
                Arc::new(move |env| {
                    let t = Arc::clone(&t);
                    Box::pin(async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req: DispatchTaskRequest = serde_json::from_value(args)
                            .map_err(|e| RuntimeError::Other(format!("invalid arguments: {e}")))?;
                        let task = t.dispatch_task(&env.to_principal(), req).await?;
                        let out =
                            serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into());
                        Ok(json!({ "output": out }))
                    })
                }),
            )?;
        }

        // ---- Cloud-side Reverse Device Tunnel WebSocket ----
        {
            let d = Arc::clone(&devices);
            let t = Arc::clone(&tasks);
            host.ws_register(
                "/device-tunnel",
                RouteAuthMode::Required,
                Some("agistack.cloud-edge:connect".into()),
                Arc::new(move |session| {
                    let d = Arc::clone(&d);
                    let t = Arc::clone(&t);
                    Box::pin(async move {
                        handle_device_tunnel(session, d, t).await;
                    })
                }),
            )?;
        }

        // ---- HTTP Routes ----
        {
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |_req| {
                    let c = Arc::clone(&c);
                    async move { PluginHttpResponse::ok_json(&c.status()) }
                }),
            )?;
        }

        {
            let d = Arc::clone(&devices);
            let c = Arc::clone(&client);
            let is_desktop = self.runtime_profile.eq_ignore_ascii_case("desktop");
            host.routes_register(
                "GET",
                "/devices",
                route_handler(move |req| {
                    let d = Arc::clone(&d);
                    let c = Arc::clone(&c);
                    async move {
                        if is_desktop && c.status().connected {
                            if let Ok(remote) = c.list_cloud_devices().await {
                                return PluginHttpResponse::ok_json(&remote);
                            }
                        }
                        match d.list_for_principal(&req.principal).await {
                            Ok(list) => PluginHttpResponse::ok_json(&json!({ "devices": list })),
                            Err(e) => json_err(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let d = Arc::clone(&devices);
            host.routes_register(
                "POST",
                "/devices/presence",
                route_handler(move |req| {
                    let d = Arc::clone(&d);
                    async move {
                        let body: DevicePresenceRequest = match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => {
                                return json_err(400, format!("invalid presence payload: {e}"))
                            }
                        };
                        match d.record_web_presence(&req.principal, body).await {
                            Ok(dev) => PluginHttpResponse::ok_json(&dev),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let d = Arc::clone(&devices);
            host.routes_register(
                "DELETE",
                "/devices/{device_id}",
                route_handler(move |req| {
                    let d = Arc::clone(&d);
                    async move {
                        let device_id = req
                            .path_params
                            .get("device_id")
                            .cloned()
                            .unwrap_or_default();
                        match d.forget_device(&req.principal, &device_id).await {
                            Ok(removed) => PluginHttpResponse::ok_json(&json!({
                                "ok": true,
                                "removed": removed,
                                "device_id": device_id,
                            })),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register(
                "POST",
                "/tasks",
                route_handler(move |req| {
                    let t = Arc::clone(&t);
                    async move {
                        let body: DispatchTaskRequest = match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => {
                                return json_err(400, format!("invalid dispatch payload: {e}"))
                            }
                        };
                        match t.dispatch_task(&req.principal, body).await {
                            Ok(task) => PluginHttpResponse::ok_json(&task),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register(
                "GET",
                "/tasks",
                route_handler(move |req| {
                    let t = Arc::clone(&t);
                    async move {
                        match t.list_tasks(&req.principal) {
                            Ok(list) => PluginHttpResponse::ok_json(&json!({ "tasks": list })),
                            Err(e) => json_err(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register(
                "GET",
                "/tasks/{task_id}",
                route_handler(move |req| {
                    let t = Arc::clone(&t);
                    async move {
                        let task_id = req.path_params.get("task_id").cloned().unwrap_or_default();
                        match t.get_task(&req.principal, &task_id) {
                            Ok(Some(task)) => PluginHttpResponse::ok_json(&task),
                            Ok(None) => json_err(404, format!("task '{task_id}' not found")),
                            Err(e) => json_err(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register(
                "POST",
                "/tasks/{task_id}/cancel",
                route_handler(move |req| {
                    let t = Arc::clone(&t);
                    async move {
                        let task_id = req.path_params.get("task_id").cloned().unwrap_or_default();
                        match t.cancel_task(&req.principal, &task_id).await {
                            Ok(task) => PluginHttpResponse::ok_json(&task),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register(
                "POST",
                "/tasks/{task_id}/approve",
                route_handler(move |req| {
                    let t = Arc::clone(&t);
                    async move {
                        let task_id = req.path_params.get("task_id").cloned().unwrap_or_default();
                        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                        let call_id = body
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let decision = body
                            .get("decision")
                            .and_then(Value::as_str)
                            .unwrap_or("deny")
                            .to_string();
                        match t
                            .resolve_approval(&req.principal, &task_id, call_id, decision)
                            .await
                        {
                            Ok(()) => PluginHttpResponse::ok_json(&json!({ "ok": true })),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/cloud/status",
                route_handler(move |_req| {
                    let c = Arc::clone(&c);
                    async move { PluginHttpResponse::ok_json(&c.status()) }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "POST",
                "/cloud/connect",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        let body: ConnectCloudRequest = match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => {
                                return json_err(400, format!("invalid connect payload: {e}"))
                            }
                        };
                        match c.connect(body).await {
                            Ok(st) => PluginHttpResponse::ok_json(&st),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "POST",
                "/cloud/disconnect",
                route_handler(move |_req| {
                    let c = Arc::clone(&c);
                    async move { PluginHttpResponse::ok_json(&c.disconnect().await) }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/sessions/{session_id}/target",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        let sid = req
                            .path_params
                            .get("session_id")
                            .cloned()
                            .unwrap_or_default();
                        let target = c.get_session_target(&req.principal.tenant_id, &sid).await;
                        PluginHttpResponse::ok_json(&json!({
                            "session_id": sid,
                            "target": target,
                        }))
                    }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "PUT",
                "/sessions/{session_id}/target",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        let sid = req
                            .path_params
                            .get("session_id")
                            .cloned()
                            .unwrap_or_default();
                        let target: ExecutionTarget = match serde_json::from_slice(&req.body) {
                            Ok(v) => v,
                            Err(e) => return json_err(400, format!("invalid target payload: {e}")),
                        };
                        match c
                            .set_session_target(&req.principal.tenant_id, &sid, target)
                            .await
                        {
                            Ok(saved) => PluginHttpResponse::ok_json(&json!({
                                "session_id": sid,
                                "target": saved,
                            })),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_cloud_edge_contracts::{DeviceKind, DeviceStatus, DispatchedTaskStatus};
    use agistack_plugin_sdk::native::{PluginHttpBody, PluginHttpRequest, PrincipalContext};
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

        let bob_resp =
            (list_route.handler)(http_req("GET", "/devices", json!({}), bob.clone())).await;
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
    }
}
