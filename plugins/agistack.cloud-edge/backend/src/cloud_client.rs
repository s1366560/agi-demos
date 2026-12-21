//! Desktop / Client-side Cloud connection, reverse WebSocket tunnel,
//! incoming Cloud-to-Client task execution, and outgoing Local vs. Cloud session proxy (Goals 1 & 2).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_cloud_edge_contracts::{
    CloudConnectionStatusDto, ConnectCloudRequest, DeviceKind, DeviceTunnelFrame, ExecutionTarget,
};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND, TOPIC_AGENT_CMD_STEER,
};
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

#[cfg(test)]
#[path = "device_receipt_tests.rs"]
mod device_receipt_tests;
#[path = "device_receipts.rs"]
mod device_receipts;
#[path = "tunnel_client.rs"]
mod tunnel_client;

#[derive(Default)]
struct Connection {
    generation: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Connection {
    async fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            // A replaced task may still be completing a synchronous write.
            // Wait for it to exit before publishing a new connection state.
            let _ = task.await;
        }
    }
}

fn endpoint(raw: &str) -> RuntimeResult<String> {
    let invalid = || RuntimeError::Other("invalid cloud URL".into());
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| invalid())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

const SECRET_CLOUD_AUTH_TOKEN: &str = "cloud_auth_token";
const TARGETS: &str = "edge.target.v1";
const STORAGE_DEVICE_ID: &str = "client/device_id";
const STORAGE_SESSION_TARGETS_PREFIX: &str = "session_targets/";

#[derive(Clone)]
struct CloudBinding {
    cloud_url: String,
    token: String,
    user_id: String,
    owner: (String, String),
    scope: String,
    user_email: Option<String>,
    tenant_id: Option<String>,
}

/// Manages Desktop/Client outbound Cloud binding, reverse WS tunnel, and session target routing.
pub(crate) struct CloudEdgeClient {
    host: ScopedHostApi,
    runtime_profile: String,
    shared_targets: bool,
    http: reqwest::Client,
    device_id: RwLock<String>,
    device_name: RwLock<String>,
    allow_remote_dispatch: RwLock<bool>,
    binding: RwLock<Option<CloudBinding>>,
    connection: tokio::sync::Mutex<Connection>,
    tunnel_state: RwLock<(&'static str, Option<&'static str>)>,
    paired_cloud_sessions: RwLock<BTreeMap<(String, String), String>>,
    dispatched_task_sessions: RwLock<BTreeMap<String, String>>,
    receipt_lock: tokio::sync::Mutex<()>,
}

impl CloudEdgeClient {
    fn http_builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(60))
    }

    pub fn new(host: ScopedHostApi, runtime_profile: String) -> RuntimeResult<Self> {
        let http = Self::http_builder()
            .build()
            .map_err(|_| RuntimeError::Other("cloud client unavailable".into()))?;
        let default_name = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| format!("agistack-{runtime_profile}"));
        Ok(Self {
            shared_targets: host.journal("agistack.cloud-edge:read").is_ok_and(|j| {
                j.shared_scheduling() || runtime_profile.eq_ignore_ascii_case("cloud")
            }),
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
            connection: Default::default(),
            tunnel_state: RwLock::new(("disconnected", None)),
            paired_cloud_sessions: RwLock::new(BTreeMap::new()),
            dispatched_task_sessions: RwLock::new(BTreeMap::new()),
            receipt_lock: Default::default(),
        })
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
            .unwrap_or(false)
    }

    pub fn owns_binding(&self, p: &PrincipalContext) -> bool {
        self.binding.read().is_ok_and(|slot| {
            slot.as_ref()
                .is_none_or(|b| b.owner.0 == p.tenant_id && b.owner.1 == p.user_id)
        })
    }

    pub fn status(&self) -> CloudConnectionStatusDto {
        let binding = self.binding.read().unwrap_or_else(|e| e.into_inner());
        let (tunnel_state, last_error) =
            *self.tunnel_state.read().unwrap_or_else(|e| e.into_inner());
        CloudConnectionStatusDto {
            runtime_profile: self.runtime_profile.clone(),
            connected: binding.is_some() && tunnel_state == "connected",
            tunnel_state: tunnel_state.into(),
            cloud_url: binding
                .as_ref()
                .map(|b| b.cloud_url.clone())
                .unwrap_or_default(),
            device_id: self.device_id(),
            device_name: self.device_name(),
            user_email: binding.as_ref().and_then(|b| b.user_email.clone()),
            tenant_id: binding.as_ref().and_then(|b| b.tenant_id.clone()),
            allow_remote_dispatch: self.allow_remote_dispatch(),
            last_error: last_error.map(str::to_owned),
        }
    }

    pub async fn get_session_target(
        &self,
        tenant_id: &str,
        session_id: &str,
        journal: Option<&ScopedJournal>,
    ) -> RuntimeResult<ExecutionTarget> {
        if self.shared_targets {
            let j = journal
                .ok_or_else(|| RuntimeError::Other("execution target unavailable".into()))?;
            let p = j.bound_principal()?;
            if tenant_id != p.tenant_id || session_id.is_empty() {
                return Err(RuntimeError::Other(
                    "execution target scope mismatch".into(),
                ));
            }
            let query = JournalQuery {
                category: TARGETS.into(),
                channel: session_id.into(),
                through: i64::MAX,
                reverse: true,
                limit: 1,
                ..Default::default()
            };
            if let Some(row) = j.page(tenant_id, &p.user_id, query).await?.first() {
                return serde_json::from_str(&row.body)
                    .map_err(|_| RuntimeError::Other("invalid execution target".into()));
            }
        }
        // Desktop and pre-journal installations keep their original local targets.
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
        journal: RuntimeResult<ScopedJournal>,
    ) -> RuntimeResult<ExecutionTarget> {
        if self.shared_targets {
            let j = journal?;
            let p = j.bound_principal()?;
            if tenant_id != p.tenant_id || session_id.is_empty() {
                return Err(RuntimeError::Other(
                    "execution target scope mismatch".into(),
                ));
            }
            for _ in 0..16 {
                let (rev, body) = j
                    .load(tenant_id, &p.user_id)
                    .await?
                    .unwrap_or((0, "{}".into()));
                let batch = JournalBatch {
                    expected_revision: rev,
                    body,
                    append: vec![JournalEntry {
                        category: TARGETS.into(),
                        channel: session_id.into(),
                        item: String::new(),
                        seq: rev.checked_add(1).ok_or_else(|| {
                            RuntimeError::Other("journal revision exhausted".into())
                        })?,
                        body: json!(target).to_string(),
                    }],
                    ..Default::default()
                };
                if j.compare_and_append(tenant_id, &p.user_id, batch).await? {
                    return Ok(target);
                }
            }
            return Err(RuntimeError::Other("execution target busy".into()));
        }

        let key = format!("{STORAGE_SESSION_TARGETS_PREFIX}{session_id}");
        self.host
            .storage_set(tenant_id, &key, serde_json::json!(target))
            .await?;
        Ok(target)
    }

    pub async fn connect(
        self: &Arc<Self>,
        p: &PrincipalContext,
        req: ConnectCloudRequest,
    ) -> RuntimeResult<CloudConnectionStatusDto> {
        let cloud_url = endpoint(&req.cloud_url)?;
        let generation = {
            let mut connection = self.connection.lock().await;
            if self.runtime_profile == "cloud" || !self.owns_binding(p) {
                return Err(RuntimeError::Other("cloud binding denied".into()));
            }
            connection.generation = connection.generation.wrapping_add(1);
            connection.generation
        };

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
                .map_err(|_| RuntimeError::Other("cloud login failed".into()))?;
            if !login_resp.status().is_success() {
                return Err(RuntimeError::Other(format!(
                    "cloud login rejected ({})",
                    login_resp.status()
                )));
            }
            let body: Value = login_resp
                .json()
                .await
                .map_err(|_| RuntimeError::Other("invalid login response".into()))?;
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
            .map_err(|_| RuntimeError::Other("cloud auth verify failed".into()))?;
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

        let user_id = me["user_id"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| RuntimeError::Other("cloud identity unavailable".into()))?;
        let owner = tenant_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| RuntimeError::Other("cloud tenant unavailable".into()))?;
        let scope = json!([
            cloud_url,
            me["project_id"],
            owner,
            user_id,
            self.device_id()
        ])
        .to_string();

        // Network verification runs outside the lifecycle lock. A disconnect
        // or a newer connection invalidates every earlier in-flight attempt.
        let mut connection = self.connection.lock().await;
        if generation != connection.generation || !self.owns_binding(p) {
            return Err(RuntimeError::Other("cloud connection superseded".into()));
        }
        self.host
            .secret_set("default", SECRET_CLOUD_AUTH_TOKEN, &token)
            .await
            .map_err(|_| RuntimeError::Other("cloud credential storage unavailable".into()))?;
        connection.stop().await;
        let binding = CloudBinding {
            user_id: user_id.into(),
            owner: (p.tenant_id.clone(), p.user_id.clone()),
            scope,
            cloud_url,
            token,
            user_email,
            tenant_id,
        };
        {
            let mut current = self.binding.write().unwrap_or_else(|e| e.into_inner());
            self.set_tunnel_state("connecting", None);
            if let Some(name) = req
                .device_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                *self.device_name.write().unwrap_or_else(|e| e.into_inner()) = name.to_owned();
            }
            *current = Some(binding.clone());
        }
        connection.task = Some(tokio::spawn(
            Arc::clone(self).run_tunnel_loop(binding, Duration::from_secs(15)),
        ));
        Ok(self.status())
    }

    pub async fn disconnect(&self) -> CloudConnectionStatusDto {
        let mut connection = self.connection.lock().await;
        connection.generation = connection.generation.wrapping_add(1);
        connection.stop().await;
        {
            let mut current = self.binding.write().unwrap_or_else(|e| e.into_inner());
            *current = None;
            self.set_tunnel_state("disconnected", None);
        }
        // Shutdown also drains unbound Cloud hosts and retired generations.
        // Only the active device writer can clear the shared vault entry.
        if self.runtime_profile != "cloud"
            && self.host.is_current()
            && self
                .host
                .secret_delete("default", SECRET_CLOUD_AUTH_TOKEN)
                .await
                .is_err()
        {
            tracing::warn!("could not remove cloud credential from vault");
        }
        self.status()
    }

    async fn handle_incoming_tunnel_frame(
        self: &Arc<Self>,
        frame: DeviceTunnelFrame,
        out_tx: mpsc::Sender<DeviceTunnelFrame>,
        scope: &str,
    ) {
        match frame {
            DeviceTunnelFrame::TaskReceiptQuery { task_id } => {
                if let Ok(Some(frame)) = self
                    .saved_receipt(&device_receipts::key(scope, &task_id), &task_id)
                    .await
                {
                    let _ = out_tx.try_send(frame);
                }
            }
            DeviceTunnelFrame::TaskDispatch {
                task_id,
                prompt,
                preset_id,
                ..
            } => {
                self.start_device_task(scope, task_id, prompt, preset_id, out_tx)
                    .await;
            }
            DeviceTunnelFrame::TaskCancel { task_id } => {
                self.cancel_device_task(scope, &task_id, out_tx).await;
            }
            DeviceTunnelFrame::TaskSteer { task_id, message } => {
                let sid = self
                    .dispatched_task_sessions
                    .read()
                    .ok()
                    .and_then(|g| g.get(&device_receipts::key(scope, &task_id)).cloned());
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
            // Approval is local to the device until an authenticated
            // challenge and acknowledgement are both available on the wire.
            DeviceTunnelFrame::TaskApprovalResolve { .. } => {}
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RemoteTurn<'a> {
    Dispatch {
        message: &'a str,
        preset_id: Option<&'a str>,
        operation_id: Option<&'a str>,
    },
    Query {
        operation_id: &'a str,
        task_id: &'a str,
        include_final_text: bool,
    },
}

#[path = "hub.rs"]
pub(crate) mod hub;

#[path = "cloud_proxy.rs"]
pub(crate) mod proxy;

pub(crate) type SharedCloudEdgeClient = Arc<CloudEdgeClient>;
