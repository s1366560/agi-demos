//! HTTP route registrations for `agistack.cloud-edge` (extracted from `plugin.rs`).

use std::sync::Arc;

use agistack_cloud_edge_contracts::{
    ConnectCloudRequest, DevicePresenceRequest, DispatchTaskRequest, ExecutionTarget,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};

use crate::cloud_client::hub::HubRequest;
use crate::cloud_client::SharedCloudEdgeClient;
use crate::device_registry::SharedDeviceRegistry;
use crate::task_dispatcher::SharedTaskDispatcher;

fn json_err(status: u16, msg: impl Into<String>) -> PluginHttpResponse {
    PluginHttpResponse::json(status, &json!({ "error": msg.into() }))
}

pub(crate) fn register_routes(
    host: &ScopedHostApi,
    runtime_profile: &str,
    devices: &SharedDeviceRegistry,
    tasks: &SharedTaskDispatcher,
    client: &SharedCloudEdgeClient,
) -> RuntimeResult<()> {
    let is_cloud = runtime_profile.eq_ignore_ascii_case("cloud");

    {
        let c = Arc::clone(client);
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
        let c = Arc::clone(client);
        host.routes_register(
            "GET",
            "/sync/status",
            route_handler(move |req| {
                let c = Arc::clone(&c);
                async move {
                    if !c.owns_binding(&req.principal) {
                        return json_err(403, "cloud binding denied");
                    }
                    let st = c.status();
                    PluginHttpResponse::ok_json(&json!({
                        "enabled": st.connected,
                        "connected": st.connected,
                        "tunnel_state": st.tunnel_state,
                        "runtime_profile": st.runtime_profile,
                        "device_id": st.device_id,
                        "active_dispatched_tasks": c.active_dispatched_task_count(),
                        "last_error": st.last_error,
                    }))
                }
            }),
        )?;
    }

    {
        let d = Arc::clone(devices);
        let c = Arc::clone(client);
        host.routes_register_with_journal("GET", "/devices", move |req, journal| {
            let d = Arc::clone(&d);
            let c = Arc::clone(&c);
            async move {
                if let Some(res) = c.hub_response(&req.principal, HubRequest::Devices).await {
                    return res;
                }
                match d
                    .visible_devices(&req.principal, journal.as_ref().ok())
                    .await
                {
                    Ok(list) => PluginHttpResponse::ok_json(&json!({ "devices": list })),
                    Err(e) => json_err(500, e.to_string()),
                }
            }
        })?;
    }

    {
        let d = Arc::clone(devices);
        host.routes_register(
            "POST",
            "/devices/presence",
            route_handler(move |req| {
                let d = Arc::clone(&d);
                async move {
                    let body: DevicePresenceRequest = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(e) => return json_err(400, format!("invalid presence payload: {e}")),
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
        let c = Arc::clone(client);
        let d = Arc::clone(devices);
        host.routes_register_with_journal(
            "DELETE",
            "/devices/{device_id}",
            move |req, journal| {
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
                    let Ok(journal) = journal else {
                        return json_err(403, "device journal denied");
                    };
                    match d
                        .forget_with_journal(&req.principal, &journal, &device_id)
                        .await
                    {
                        Ok(removed) => PluginHttpResponse::ok_json(&json!({
                            "ok": true,
                            "removed": removed,
                            "device_id": device_id,
                        })),
                        Err(e) => json_err(400, e.to_string()),
                    }
                }
            },
        )?;
    }

    {
        let c = Arc::clone(client);
        let t = Arc::clone(tasks);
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
        let c = Arc::clone(client);
        let t = Arc::clone(tasks);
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
        let c = Arc::clone(client);
        let t = Arc::clone(tasks);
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
        let c = Arc::clone(client);
        let t = Arc::clone(tasks);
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
        let t = Arc::clone(tasks);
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
        let c = Arc::clone(client);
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
        let c = Arc::clone(client);
        host.routes_register(
            "POST",
            "/cloud/connect",
            route_handler(move |req| {
                let c = Arc::clone(&c);
                async move {
                    if is_cloud {
                        return json_err(
                            403,
                            "outbound cloud binding is disabled on the cloud profile",
                        );
                    }
                    let body: ConnectCloudRequest = match serde_json::from_slice(&req.body) {
                        Ok(v) => v,
                        Err(e) => return json_err(400, format!("invalid connect payload: {e}")),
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
        let c = Arc::clone(client);
        host.routes_register(
            "POST",
            "/cloud/disconnect",
            route_handler(move |req| {
                let c = Arc::clone(&c);
                async move {
                    if is_cloud {
                        return json_err(
                            403,
                            "outbound cloud binding is disabled on the cloud profile",
                        );
                    }
                    if !c.owns_binding(&req.principal) {
                        return json_err(403, "cloud binding denied");
                    }
                    PluginHttpResponse::ok_json(&c.disconnect().await)
                }
            }),
        )?;
    }

    {
        let c = Arc::clone(client);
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
                        .get_session_target(&req.principal.tenant_id, &sid, journal.as_ref().ok())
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
        let c = Arc::clone(client);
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
