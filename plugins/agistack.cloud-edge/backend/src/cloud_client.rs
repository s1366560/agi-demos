//! Desktop / Client-side Cloud connection, reverse WebSocket tunnel,
//! incoming Cloud-to-Client task execution, and outgoing Local vs. Cloud session proxy (Goals 1 & 2).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_cloud_edge_contracts::{
    CloudConnectionStatusDto, ConnectCloudRequest, DeviceKind, DeviceTunnelFrame, ExecutionTarget,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_APPROVAL, TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_STEER,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

const SECRET_CLOUD_AUTH_TOKEN: &str = "cloud_auth_token";
const STORAGE_DEVICE_ID: &str = "client/device_id";
const STORAGE_SESSION_TARGETS_PREFIX: &str = "session_targets/";

#[derive(Debug, Clone)]
struct CloudBinding {
    cloud_url: String,
    token: String,
    user_email: Option<String>,
    tenant_id: Option<String>,
}

/// Manages Desktop/Client outbound Cloud binding, reverse WS tunnel, and session target routing.
pub(crate) struct CloudEdgeClient {
    host: ScopedHostApi,
    runtime_profile: String,
    http: reqwest::Client,
    device_id: RwLock<String>,
    device_name: RwLock<String>,
    allow_remote_dispatch: RwLock<bool>,
    binding: RwLock<Option<CloudBinding>>,
    tunnel_state: RwLock<String>,
    last_error: RwLock<Option<String>>,
    tunnel_task: RwLock<Option<tokio::task::JoinHandle<()>>>,
    paired_cloud_sessions: RwLock<BTreeMap<(String, String), String>>,
    dispatched_task_sessions: RwLock<BTreeMap<String, String>>,
}

impl CloudEdgeClient {
    pub fn new(host: ScopedHostApi, runtime_profile: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let default_name = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| format!("agistack-{runtime_profile}"));
        Self {
            host,
            runtime_profile,
            http,
            device_id: RwLock::new(format!(
                "dev-{}",
                &Uuid::new_v4().simple().to_string()[..12]
            )),
            device_name: RwLock::new(default_name),
            allow_remote_dispatch: RwLock::new(true),
            binding: RwLock::new(None),
            tunnel_state: RwLock::new("disconnected".into()),
            last_error: RwLock::new(None),
            tunnel_task: RwLock::new(None),
            paired_cloud_sessions: RwLock::new(BTreeMap::new()),
            dispatched_task_sessions: RwLock::new(BTreeMap::new()),
        }
    }

    pub async fn init_identity(&self) {
        if let Ok(Some(val)) = self.host.storage_get("default", STORAGE_DEVICE_ID).await {
            if let Some(existing) = val.as_str().filter(|s| !s.trim().is_empty()) {
                if let Ok(mut g) = self.device_id.write() {
                    *g = existing.to_string();
                }
                return;
            }
        }
        let generated = self.device_id();
        let _ = self
            .host
            .storage_set("default", STORAGE_DEVICE_ID, Value::String(generated))
            .await;
    }

    pub fn device_id(&self) -> String {
        self.device_id
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn device_name(&self) -> String {
        self.device_name
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn set_allow_remote_dispatch(&self, allow: bool) {
        if let Ok(mut g) = self.allow_remote_dispatch.write() {
            *g = allow;
        }
    }

    pub fn allow_remote_dispatch(&self) -> bool {
        self.allow_remote_dispatch
            .read()
            .map(|g| *g)
            .unwrap_or(true)
    }

    pub fn status(&self) -> CloudConnectionStatusDto {
        let binding = self.binding.read().ok().and_then(|g| g.clone());
        let tunnel_state = self
            .tunnel_state
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "disconnected".into());
        let last_error = self.last_error.read().ok().and_then(|g| g.clone());
        CloudConnectionStatusDto {
            runtime_profile: self.runtime_profile.clone(),
            connected: binding.is_some() && tunnel_state == "connected",
            tunnel_state,
            cloud_url: binding
                .as_ref()
                .map(|b| b.cloud_url.clone())
                .unwrap_or_default(),
            device_id: self.device_id(),
            device_name: self.device_name(),
            user_email: binding.as_ref().and_then(|b| b.user_email.clone()),
            tenant_id: binding.as_ref().and_then(|b| b.tenant_id.clone()),
            allow_remote_dispatch: self.allow_remote_dispatch(),
            last_error,
        }
    }

    pub async fn get_session_target(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> RuntimeResult<ExecutionTarget> {
        let key = format!("{STORAGE_SESSION_TARGETS_PREFIX}{session_id}");
        match self.host.storage_get(tenant_id, &key).await? {
            Some(value) => serde_json::from_value(value)
                .map_err(|_| RuntimeError::Other("invalid execution target".into())),
            None => Ok(ExecutionTarget::Local),
        }
    }

    pub async fn set_session_target(
        &self,
        tenant_id: &str,
        session_id: &str,
        target: ExecutionTarget,
    ) -> RuntimeResult<ExecutionTarget> {
        let key = format!("{STORAGE_SESSION_TARGETS_PREFIX}{session_id}");
        self.host
            .storage_set(tenant_id, &key, serde_json::json!(target))
            .await?;
        Ok(target)
    }

    pub async fn connect(
        self: &Arc<Self>,
        req: ConnectCloudRequest,
    ) -> RuntimeResult<CloudConnectionStatusDto> {
        let cloud_url = req.cloud_url.trim().trim_end_matches('/').to_string();
        if cloud_url.is_empty() {
            return Err(RuntimeError::Other("cloud_url must not be empty".into()));
        }
        if let Some(name) = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(mut g) = self.device_name.write() {
                *g = name.to_string();
            }
        }

        let token = if let Some(tok) = req
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            tok.to_string()
        } else if let (Some(email), Some(password)) =
            (req.email.as_deref(), req.password.as_deref())
        {
            let login_resp = self
                .http
                .post(format!("{cloud_url}/api/v1/auth/login"))
                .json(&json!({ "email": email, "password": password }))
                .send()
                .await
                .map_err(|e| RuntimeError::Other(format!("cloud login failed: {e}")))?;
            if !login_resp.status().is_success() {
                return Err(RuntimeError::Other(format!(
                    "cloud login rejected ({})",
                    login_resp.status()
                )));
            }
            let body: Value = login_resp
                .json()
                .await
                .map_err(|e| RuntimeError::Other(format!("invalid login response: {e}")))?;
            body.get("token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| RuntimeError::Other("cloud login response missing token".into()))?
        } else {
            return Err(RuntimeError::Other(
                "connect requires either 'token' or ('email' + 'password')".into(),
            ));
        };

        // Verify identity against Cloud /api/v1/auth/me.
        let me_resp = self
            .http
            .get(format!("{cloud_url}/api/v1/auth/me"))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| RuntimeError::Other(format!("cloud auth verify failed: {e}")))?;
        if !me_resp.status().is_success() {
            return Err(RuntimeError::Other(format!(
                "cloud token rejected by /api/v1/auth/me ({})",
                me_resp.status()
            )));
        }
        let me: Value = me_resp.json().await.unwrap_or(Value::Null);
        let user_email = me.get("email").and_then(Value::as_str).map(str::to_string);
        let tenant_id = me
            .get("tenant_id")
            .and_then(Value::as_str)
            .map(str::to_string);

        // Store token securely in ApplicationCredentialVault via ScopedSecretPort (never OS keychain).
        let _ = self
            .host
            .secret_set("default", SECRET_CLOUD_AUTH_TOKEN, &token)
            .await;

        let binding = CloudBinding {
            cloud_url,
            token,
            user_email,
            tenant_id,
        };
        if let Ok(mut g) = self.binding.write() {
            *g = Some(binding.clone());
        }
        if let Ok(mut g) = self.last_error.write() {
            *g = None;
        }
        self.spawn_tunnel(binding);
        Ok(self.status())
    }

    pub async fn disconnect(&self) -> CloudConnectionStatusDto {
        if let Ok(mut task) = self.tunnel_task.write() {
            if let Some(handle) = task.take() {
                handle.abort();
            }
        }
        if let Ok(mut g) = self.binding.write() {
            *g = None;
        }
        if let Ok(mut g) = self.tunnel_state.write() {
            *g = "disconnected".into();
        }
        let _ = self
            .host
            .secret_delete("default", SECRET_CLOUD_AUTH_TOKEN)
            .await;
        self.status()
    }

    fn spawn_tunnel(self: &Arc<Self>, binding: CloudBinding) {
        if let Ok(mut task) = self.tunnel_task.write() {
            if let Some(prev) = task.take() {
                prev.abort();
            }
            let client = Arc::clone(self);
            *task = Some(tokio::spawn(async move {
                client.run_tunnel_loop(binding).await;
            }));
        }
    }

    async fn mint_cloud_ws_ticket(&self, binding: &CloudBinding) -> RuntimeResult<String> {
        let resp = self
            .http
            .post(format!("{}/api/v1/ws/ticket", binding.cloud_url))
            .bearer_auth(&binding.token)
            .send()
            .await
            .map_err(|e| RuntimeError::Other(format!("mint cloud ws ticket failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(RuntimeError::Other(format!(
                "cloud ws ticket rejected ({})",
                resp.status()
            )));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| RuntimeError::Other(format!("invalid ws ticket body: {e}")))?;
        body.get("ticket")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| RuntimeError::Other("ws ticket response missing 'ticket'".into()))
    }

    fn to_ws_base(http_url: &str) -> String {
        if let Some(rest) = http_url.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = http_url.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            http_url.to_string()
        }
    }

    async fn run_tunnel_loop(self: Arc<Self>, binding: CloudBinding) {
        let mut backoff_ms = 500u64;
        loop {
            if let Ok(mut g) = self.tunnel_state.write() {
                *g = "connecting".into();
            }
            let ticket = match self.mint_cloud_ws_ticket(&binding).await {
                Ok(t) => t,
                Err(e) => {
                    if let Ok(mut g) = self.last_error.write() {
                        *g = Some(e.to_string());
                    }
                    if let Ok(mut g) = self.tunnel_state.write() {
                        *g = "reconnecting".into();
                    }
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(15_000);
                    continue;
                }
            };

            let ws_url = format!(
                "{}/api/v1/p/{}/ws/device-tunnel?ticket={}",
                Self::to_ws_base(&binding.cloud_url),
                crate::CLOUD_EDGE_PLUGIN_ID,
                ticket
            );

            let ws_stream = match tokio_tungstenite::connect_async(&ws_url).await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    if let Ok(mut g) = self.last_error.write() {
                        *g = Some(format!("tunnel connect failed: {e}"));
                    }
                    if let Ok(mut g) = self.tunnel_state.write() {
                        *g = "reconnecting".into();
                    }
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(15_000);
                    continue;
                }
            };

            backoff_ms = 500;
            if let Ok(mut g) = self.tunnel_state.write() {
                *g = "connected".into();
            }
            if let Ok(mut g) = self.last_error.write() {
                *g = None;
            }

            let (mut ws_write, mut ws_read) = ws_stream.split();
            let (out_tx, mut out_rx) = mpsc::channel::<DeviceTunnelFrame>(128);

            let hello = DeviceTunnelFrame::DeviceHello {
                device_id: self.device_id(),
                device_name: self.device_name(),
                kind: if self.runtime_profile == "desktop" {
                    DeviceKind::Desktop
                } else {
                    DeviceKind::Headless
                },
                platform: std::env::consts::OS.to_string(),
                arch: std::env::consts::ARCH.to_string(),
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                capabilities: vec![
                    "local_agent".into(),
                    "local_tools".into(),
                    "workspace".into(),
                ],
                workspaces: Vec::new(),
            };
            let _ = out_tx.send(hello).await;

            let mut hb_interval = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = hb_interval.tick() => {
                        let active_tasks = self.dispatched_task_sessions.read().map(|g| g.len()).unwrap_or(0);
                        let hb = DeviceTunnelFrame::Heartbeat {
                            device_id: self.device_id(),
                            active_tasks,
                            ts_ms: crate::device_registry::now_ms(),
                        };
                        if let Ok(text) = serde_json::to_string(&hb) {
                            if ws_write.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    outbound = out_rx.recv() => {
                        let Some(frame) = outbound else { break; };
                        if let Ok(text) = serde_json::to_string(&frame) {
                            if ws_write.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                    }
                    inbound = ws_read.next() => {
                        let Some(Ok(msg)) = inbound else { break; };
                        let Message::Text(text) = msg else { continue; };
                        let Ok(frame) = serde_json::from_str::<DeviceTunnelFrame>(&text) else {
                            continue;
                        };
                        self.handle_incoming_tunnel_frame(frame, out_tx.clone()).await;
                    }
                }
            }

            if let Ok(mut g) = self.tunnel_state.write() {
                *g = "reconnecting".into();
            }
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        }
    }

    async fn handle_incoming_tunnel_frame(
        self: &Arc<Self>,
        frame: DeviceTunnelFrame,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
    ) {
        match frame {
            DeviceTunnelFrame::TaskDispatch {
                task_id,
                prompt,
                preset_id,
                ..
            } => {
                if !self.allow_remote_dispatch() {
                    let _ = out_tx
                        .send(DeviceTunnelFrame::TaskFailed {
                            task_id,
                            error: "remote task dispatch is disabled by local device policy".into(),
                        })
                        .await;
                    return;
                }
                let remote_session_id = format!("cloud-task-{task_id}");
                if let Ok(mut g) = self.dispatched_task_sessions.write() {
                    g.insert(task_id.clone(), remote_session_id.clone());
                }
                let _ = out_tx
                    .send(DeviceTunnelFrame::TaskAck {
                        task_id: task_id.clone(),
                        remote_session_id: remote_session_id.clone(),
                    })
                    .await;

                let client = Arc::clone(self);
                tokio::spawn(async move {
                    let payload = json!({
                        "session_id": remote_session_id,
                        "message": prompt,
                        "preset_id": preset_id,
                        "bypass_execution_router": true,
                    });
                    let res = client
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_SEND,
                            payload,
                        )
                        .await;
                    if let Ok(mut g) = client.dispatched_task_sessions.write() {
                        g.remove(&task_id);
                    }
                    match res {
                        Ok(val)
                            if val["session_id"] == remote_session_id
                                && val["reason"] == "completed"
                                && val["turn"].as_u64().is_some() =>
                        {
                            let final_text = val
                                .get("final_text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let _ = out_tx
                                .send(DeviceTunnelFrame::TaskCompleted {
                                    task_id,
                                    final_text,
                                })
                                .await;
                        }
                        other => {
                            let code = match other {
                                Ok(val)
                                    if val["session_id"] == remote_session_id
                                        && val["reason"] == "aborted"
                                        && val["turn"].as_u64().is_some() =>
                                {
                                    "AGENT_ABORTED"
                                }
                                _ => "AGENT_COMPLETION_UNCONFIRMED",
                            };
                            let _ = out_tx
                                .send(DeviceTunnelFrame::TaskFailed {
                                    task_id,
                                    error: code.into(),
                                })
                                .await;
                        }
                    }
                });
            }
            DeviceTunnelFrame::TaskCancel { task_id } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&task_id).cloned());
                if let Some(session_id) = sid {
                    let _ = self
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_CANCEL,
                            json!({ "session_id": session_id, "bypass_execution_router": true }),
                        )
                        .await;
                }
            }
            DeviceTunnelFrame::TaskSteer { task_id, message } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&task_id).cloned());
                if let Some(session_id) = sid {
                    let _ = self
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_STEER,
                            json!({
                                "session_id": session_id,
                                "message": message,
                                "bypass_execution_router": true,
                            }),
                        )
                        .await;
                }
            }
            DeviceTunnelFrame::TaskApprovalResolve {
                task_id,
                call_id,
                decision,
            } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&task_id).cloned());
                if let Some(session_id) = sid {
                    let _ = self
                        .host
                        .events_request(
                            &PrincipalContext::local_desktop(),
                            TOPIC_AGENT_CMD_APPROVAL,
                            json!({
                                "session_id": session_id,
                                "call_id": call_id,
                                "decision": decision,
                                "bypass_execution_router": true,
                            }),
                        )
                        .await;
                }
            }
            _ => {}
        }
    }
}

#[path = "cloud_proxy.rs"]
mod proxy;

pub(crate) type SharedCloudEdgeClient = Arc<CloudEdgeClient>;
