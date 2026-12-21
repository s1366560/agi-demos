//! `agistack.cloud-edge` host-backed zero-privilege plugin implementation.

use std::sync::Arc;

use agistack_cloud_edge_contracts::{
    ConnectCloudRequest, DevicePresenceRequest, DispatchTaskRequest, ExecutionTarget,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_EXECUTION_CONTROL, TOPIC_AGENT_EXECUTION_DISPATCH, TOPIC_TOOLS_CATALOG,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::cloud_client::hub::HubRequest;
use crate::cloud_client::proxy::ExecutionRoute;
use crate::cloud_client::{CloudEdgeClient, RemoteTurn, SharedCloudEdgeClient};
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

    fn legacy_guest_contract(
        &self,
        _profile: &str,
        base_version: &str,
    ) -> Option<PluginManifestV2> {
        if !matches!(base_version, "0.2.0" | "0.2.1") {
            return None;
        }
        let mut previous = self.guest_contract();
        previous
            .permissions
            .required
            .retain(|cap| cap != "storage:journal:self");
        Some(previous)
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
        )?);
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
            let t = Arc::clone(&tasks);
            host.events_handle_bail_with_journal(
                TOPIC_AGENT_EXECUTION_DISPATCH,
                50,
                "agistack.cloud-edge:read",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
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
                        if sid.is_empty() || tenant_id != env.tenant_id {
                            return Err(RuntimeError::Other(
                                "execution target scope mismatch".into(),
                            ));
                        }
                        let target = c
                            .get_session_target(tenant_id, sid, journal.as_ref().ok())
                            .await?;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let route = ExecutionRoute {
                            client: &c,
                            tasks: &t,
                            journal,
                            principal: env.to_principal(),
                            sid,
                            target: &target,
                        };
                        let msg = env
                            .payload
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let preset = env.payload.get("preset_id").and_then(Value::as_str);
                        let operation = env.payload["operation_id"].as_str();
                        if !env.payload["operation_id"].is_null() && operation.is_none() {
                            return Err(RuntimeError::Other("invalid operation id".into()));
                        }
                        if env.payload["query_only"] == true
                            || env.payload["attachment_ids"]
                                .as_array()
                                .is_some_and(|ids| !ids.is_empty())
                        {
                            return Err(RuntimeError::Other("unsupported remote request".into()));
                        }
                        let delegated = route
                            .turn(RemoteTurn::Dispatch {
                                message: msg,
                                preset_id: preset,
                                operation_id: operation,
                            })
                            .await?;
                        Ok(Some(delegated))
                    }
                },
            )?;
        }
        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.events_handle_bail_with_journal(
                TOPIC_AGENT_EXECUTION_CONTROL,
                50,
                "agistack.cloud-edge:read",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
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
                        if sid.is_empty() || tenant_id != env.tenant_id {
                            return Err(RuntimeError::Other(
                                "execution target scope mismatch".into(),
                            ));
                        }
                        let target = c
                            .get_session_target(tenant_id, sid, journal.as_ref().ok())
                            .await?;
                        if target == ExecutionTarget::Local {
                            return Ok(None);
                        }
                        let route = ExecutionRoute {
                            client: &c,
                            tasks: &t,
                            journal,
                            principal: env.to_principal(),
                            sid,
                            target: &target,
                        };
                        if env.payload["action"] == "query_operation" {
                            let (Some(operation_id), Some(task_id)) = (
                                env.payload["operation_id"].as_str(),
                                env.payload["task_id"].as_str(),
                            ) else {
                                return Err(RuntimeError::Other(
                                    "remote receipt identity missing".into(),
                                ));
                            };
                            return route
                                .turn(RemoteTurn::Query {
                                    operation_id,
                                    task_id,
                                    include_final_text: env.source_plugin
                                        == "agistack.agent-runtime"
                                        && env.payload["include_final_text"] == true,
                                })
                                .await
                                .map(Some);
                        }
                        if !env.payload["expected_turn"].is_null()
                            || !env.payload["operation_id"].is_null()
                        {
                            return Err(RuntimeError::Other(
                                "remote control task unconfirmed".into(),
                            ));
                        }
                        let action = env
                            .payload
                            .get("action")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let message = env.payload.get("message").and_then(Value::as_str);
                        let res = route.control(action, message).await?;
                        Ok(Some(res))
                    }
                },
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
            let c = Arc::clone(&client);
            let d = Arc::clone(&devices);
            host.events_handle_with_journal(
                "tools.invoke.list_user_devices",
                "agistack.cloud-edge:read",
                move |_env, journal| {
                    let c = Arc::clone(&c);
                    let d = Arc::clone(&d);
                    async move {
                        // Tool envelopes identify the session. The journal holds
                        // the authenticated user who actually started this turn.
                        let principal = journal?.bound_principal()?;
                        let value = match c.hub_tool(&principal, HubRequest::Devices).await? {
                            Some(value) => value,
                            None => json!({"devices":d.list_for_principal(&principal).await?}),
                        };
                        Ok(json!({"output":value.to_string()}))
                    }
                },
            )?;
        }

        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.events_handle_with_journal(
                "tools.invoke.dispatch_device_task",
                "agistack.cloud-edge:dispatch",
                move |env, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req: DispatchTaskRequest = serde_json::from_value(args)
                            .map_err(|e| RuntimeError::Other(format!("invalid arguments: {e}")))?;
                        let journal = journal?;
                        if let Some(value) = c
                            .hub_tool(&journal.bound_principal()?, HubRequest::Dispatch(&req))
                            .await?
                        {
                            return Ok(json!({"output":value.to_string()}));
                        }
                        let task = t
                            .dispatch_task(&journal.bound_principal()?, &journal, req)
                            .await?;
                        let out =
                            serde_json::to_string_pretty(&task).unwrap_or_else(|_| "{}".into());
                        Ok(json!({ "output": out }))
                    }
                },
            )?;
        }

        // ---- Cloud-side Reverse Device Tunnel WebSocket ----
        {
            let d = Arc::clone(&devices);
            let t = Arc::clone(&tasks);
            host.ws_register_with_journal("/device-tunnel", move |session, journal| {
                let d = Arc::clone(&d);
                let t = Arc::clone(&t);
                async move {
                    handle_device_tunnel(session, d, t, journal.ok()).await;
                }
            })?;
        }

        // ---- HTTP Routes ----
        {
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/status",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        if !c.owns_binding(&req.principal) {
                            return json_err(403, "cloud binding denied");
                        }
                        PluginHttpResponse::ok_json(&c.status())
                    }
                }),
            )?;
        }

        {
            let d = Arc::clone(&devices);
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/devices",
                route_handler(move |req| {
                    let d = Arc::clone(&d);
                    let c = Arc::clone(&c);
                    async move {
                        if let Some(res) = c.hub_response(&req.principal, HubRequest::Devices).await
                        {
                            return res;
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
            let c = Arc::clone(&client);
            let d = Arc::clone(&devices);
            host.routes_register(
                "DELETE",
                "/devices/{device_id}",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    let d = Arc::clone(&d);
                    async move {
                        let device_id = req
                            .path_params
                            .get("device_id")
                            .cloned()
                            .unwrap_or_default();
                        if let Some(res) = c
                            .hub_response(&req.principal, HubRequest::Forget(&device_id))
                            .await
                        {
                            return res;
                        }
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
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.routes_register_with_journal("POST", "/tasks", move |req, journal| {
                let c = Arc::clone(&c);
                let t = Arc::clone(&t);
                async move {
                    let Ok(journal) = journal else {
                        return json_err(403, "task journal denied");
                    };
                    let body: DispatchTaskRequest = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(e) => return json_err(400, format!("invalid dispatch payload: {e}")),
                    };
                    if let Some(res) = c
                        .hub_response(&req.principal, HubRequest::Dispatch(&body))
                        .await
                    {
                        return res;
                    }
                    match t.dispatch_task(&req.principal, &journal, body).await {
                        Ok(task) => PluginHttpResponse::ok_json(&task),
                        Err(e) => json_err(400, e.to_string()),
                    }
                }
            })?;
        }

        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.routes_register_with_journal("GET", "/tasks", move |req, journal| {
                let c = Arc::clone(&c);
                let t = Arc::clone(&t);
                async move {
                    let Ok(journal) = journal else {
                        return json_err(403, "task journal denied");
                    };
                    if let Some(res) = c.hub_response(&req.principal, HubRequest::Tasks).await {
                        return res;
                    }
                    match t.list_tasks(&req.principal, &journal).await {
                        Ok(list) => PluginHttpResponse::ok_json(&json!({ "tasks": list })),
                        Err(e) => json_err(500, e.to_string()),
                    }
                }
            })?;
        }

        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.routes_register_with_journal("GET", "/tasks/{task_id}", move |req, journal| {
                let c = Arc::clone(&c);
                let t = Arc::clone(&t);
                async move {
                    let Ok(journal) = journal else {
                        return json_err(403, "task journal denied");
                    };
                    let task_id = req.path_params.get("task_id").cloned().unwrap_or_default();
                    if let Some(res) = c
                        .hub_response(&req.principal, HubRequest::Task(&task_id))
                        .await
                    {
                        return res;
                    }
                    match t.get_task(&req.principal, &journal, &task_id).await {
                        Ok(Some(task)) => PluginHttpResponse::ok_json(&task),
                        Ok(None) => json_err(404, format!("task '{task_id}' not found")),
                        Err(e) => json_err(500, e.to_string()),
                    }
                }
            })?;
        }

        {
            let c = Arc::clone(&client);
            let t = Arc::clone(&tasks);
            host.routes_register_with_journal(
                "POST",
                "/tasks/{task_id}/cancel",
                move |req, journal| {
                    let c = Arc::clone(&c);
                    let t = Arc::clone(&t);
                    async move {
                        let Ok(journal) = journal else {
                            return json_err(403, "task journal denied");
                        };
                        let task_id = req.path_params.get("task_id").cloned().unwrap_or_default();
                        if let Some(res) = c
                            .hub_response(&req.principal, HubRequest::Cancel(&task_id))
                            .await
                        {
                            return res;
                        }
                        match t.cancel_task(&req.principal, &journal, &task_id).await {
                            Ok(task) => PluginHttpResponse::ok_json(&task),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                },
            )?;
        }

        {
            let t = Arc::clone(&tasks);
            host.routes_register_with_journal(
                "POST",
                "/tasks/{task_id}/approve",
                move |req, journal| {
                    let t = Arc::clone(&t);
                    async move {
                        let Ok(journal) = journal else {
                            return json_err(403, "task journal denied");
                        };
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
                            .resolve_approval(&req.principal, &journal, &task_id, call_id, decision)
                            .await
                        {
                            Ok(()) => PluginHttpResponse::ok_json(&json!({ "ok": true })),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                },
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register(
                "GET",
                "/cloud/status",
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        if !c.owns_binding(&req.principal) {
                            return json_err(403, "cloud binding denied");
                        }
                        PluginHttpResponse::ok_json(&c.status())
                    }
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
                        match c.connect(&req.principal, body).await {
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
                route_handler(move |req| {
                    let c = Arc::clone(&c);
                    async move {
                        if !c.owns_binding(&req.principal) {
                            return json_err(403, "cloud binding denied");
                        }
                        PluginHttpResponse::ok_json(&c.disconnect().await)
                    }
                }),
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register_with_journal(
                "GET",
                "/sessions/{session_id}/target",
                move |req, journal| {
                    let c = Arc::clone(&c);
                    async move {
                        let sid = req
                            .path_params
                            .get("session_id")
                            .cloned()
                            .unwrap_or_default();
                        let Ok(target) = c
                            .get_session_target(
                                &req.principal.tenant_id,
                                &sid,
                                journal.as_ref().ok(),
                            )
                            .await
                        else {
                            return PluginHttpResponse::error(503, "execution target unavailable");
                        };
                        PluginHttpResponse::ok_json(&json!({
                            "session_id": sid,
                            "target": target,
                        }))
                    }
                },
            )?;
        }

        {
            let c = Arc::clone(&client);
            host.routes_register_with_journal(
                "PUT",
                "/sessions/{session_id}/target",
                move |req, journal| {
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
                            .set_session_target(&req.principal.tenant_id, &sid, target, journal)
                            .await
                        {
                            Ok(saved) => PluginHttpResponse::ok_json(&json!({
                                "session_id": sid,
                                "target": saved,
                            })),
                            Err(e) => json_err(400, e.to_string()),
                        }
                    }
                },
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
