//! A bound desktop presents the Cloud device registry and its matching receipts.
//! Keep local routes for standalone hosts. A failed bound request never changes
//! registry or retries a write.
use super::CloudEdgeClient;
use agistack_cloud_edge_contracts::{DispatchTaskRequest, DispatchedTaskDto, UserDeviceDto};
use agistack_plugin_sdk::native::{
    PluginHttpResponse, PrincipalContext, RuntimeError, RuntimeResult,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

pub(crate) enum HubRequest<'a> {
    Devices,
    Forget(&'a str),
    Tasks,
    Task(&'a str),
    Dispatch(&'a DispatchTaskRequest),
    Cancel(&'a str),
}

#[derive(Deserialize)]
struct Devices {
    devices: Vec<UserDeviceDto>,
}
#[derive(Deserialize)]
struct Tasks {
    tasks: Vec<DispatchedTaskDto>,
}

impl CloudEdgeClient {
    pub(crate) async fn hub_response(
        &self,
        p: &PrincipalContext,
        request: HubRequest<'_>,
    ) -> Option<PluginHttpResponse> {
        match self.forward(p, request).await {
            Ok(None) => None,
            Ok(Some(v)) => {
                Some(PluginHttpResponse::ok_json(&v).with_header("Cache-Control", "no-store"))
            }
            Err(status) => Some(PluginHttpResponse::error(
                status,
                "cloud device request unconfirmed",
            )),
        }
    }

    pub(crate) async fn hub_tool(
        &self,
        p: &PrincipalContext,
        request: HubRequest<'_>,
    ) -> RuntimeResult<Option<Value>> {
        self.forward(p, request)
            .await
            .map_err(|_| RuntimeError::Other("cloud device request unconfirmed".into()))
    }

    async fn forward(
        &self,
        p: &PrincipalContext,
        request: HubRequest<'_>,
    ) -> Result<Option<Value>, u16> {
        use HubRequest::*;
        if !self.runtime_profile.eq_ignore_ascii_case("desktop") {
            return Ok(None);
        }
        let Some(binding) = self.binding.read().map_err(|_| 503u16)?.clone() else {
            return Ok(None);
        };
        if binding.owner.0 != p.tenant_id || binding.owner.1 != p.user_id {
            return Err(403);
        }
        let (method, path, body) = match request {
            Devices => (Method::GET, "devices".into(), None),
            Forget(id)
                if !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
            {
                (Method::DELETE, format!("devices/{id}"), None)
            }
            Tasks => (Method::GET, "tasks".into(), None),
            Dispatch(req) => (Method::POST, "tasks".into(), Some(json!(req))),
            Task(id) | Cancel(id) if crate::task_dispatcher::valid_task_id(id) => match request {
                Cancel(_) => (Method::POST, format!("tasks/{id}/cancel"), Some(json!({}))),
                _ => (Method::GET, format!("tasks/{id}"), None),
            },
            _ => return Err(400),
        };
        let url = format!(
            "{}/api/v1/p/{}/{path}",
            binding.cloud_url,
            crate::CLOUD_EDGE_PLUGIN_ID
        );
        let (client, validated_url) = self
            .prepare_http(&url, std::time::Duration::from_secs(30))
            .await
            .map_err(|_| 502u16)?;
        let mut req = client
            .request(method, validated_url)
            .bearer_auth(&binding.token);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let mut res = req.send().await.map_err(|_| 502u16)?;
        if !res.status().is_success() {
            return Err(if res.status().is_client_error() {
                res.status().as_u16()
            } else {
                502
            });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| 502u16)? {
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err(502);
            }
            bytes.extend_from_slice(&chunk);
        }
        let current = self.binding.read().map_err(|_| 503u16)?;
        if !current.as_ref().is_some_and(|b| {
            b.scope == binding.scope && b.owner == binding.owner && b.token == binding.token
        }) {
            return Err(409);
        }
        // Deserialize only the public DTO for this route, never echo arbitrary
        // upstream JSON or credentials back to the renderer or a tool prompt.
        let owned = |tenant: &str, user: &str| {
            binding.tenant_id.as_deref() == Some(tenant) && user == binding.user_id
        };
        let reply = match request {
            Devices => {
                let list: self::Devices = serde_json::from_slice(&bytes).map_err(|_| 502u16)?;
                if !list.devices.iter().all(|d| owned(&d.tenant_id, &d.user_id)) {
                    return Err(502);
                }
                json!({"devices":list.devices})
            }
            Tasks => {
                let list: self::Tasks = serde_json::from_slice(&bytes).map_err(|_| 502u16)?;
                if !list.tasks.iter().all(|t| owned(&t.tenant_id, &t.user_id)) {
                    return Err(502);
                }
                json!({"tasks":list.tasks})
            }
            Forget(id) => {
                let result: Value = serde_json::from_slice(&bytes).map_err(|_| 502u16)?;
                if result["ok"] != true
                    || result["device_id"] != id
                    || !result["removed"].is_boolean()
                {
                    return Err(502);
                }
                json!({"ok":true,"device_id":id,"removed":result["removed"]})
            }
            _ => {
                let task: DispatchedTaskDto = serde_json::from_slice(&bytes).map_err(|_| 502u16)?;
                if !owned(&task.tenant_id, &task.user_id) {
                    return Err(502);
                }
                match request {
                    Task(id) | Cancel(id) if task.task_id == id => (),
                    Dispatch(input)
                        if task.target_device_id == input.device_id
                            && task.prompt == input.prompt
                            && task.source_session_id == input.source_session_id
                            && crate::task_dispatcher::dispatch_identity(
                                &task.tenant_id,
                                &task.user_id,
                                input,
                            ) == (task.idempotency_key.clone(), task.task_id.clone()) => {}
                    _ => return Err(502),
                }
                json!(task)
            }
        };
        Ok(Some(reply))
    }
}
