//! Desktop / Client-side Cloud connection, persisted binding restore, session target routing,
//! SSRF-guarded HTTP helpers, and clean shutdown vs explicit disconnect.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_cloud_edge_contracts::{
    CloudConnectionStatusDto, ConnectCloudRequest, ExecutionTarget,
};
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_net_guard::url::Url;
use agistack_net_guard::{read_response_json_strict, NetGuardPolicy};
use agistack_plugin_sdk::native::journal::{
    JournalBatch, JournalEntry, JournalQuery, ScopedJournal,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::binding_store::{
    build_inbound_execution_principal, delete_persisted_binding, load_persisted_binding,
    prepare_cloud_http, save_persisted_binding, save_persisted_binding_metadata, CloudBinding,
    MAX_CLOUD_JSON_BYTES,
};

#[cfg(test)]
#[path = "cloud_edge_p0_tests.rs"]
mod cloud_edge_p0_tests;
#[cfg(test)]
#[path = "cloud_edge_remediation_tests.rs"]
mod cloud_edge_remediation_tests;
#[cfg(test)]
#[path = "cloud_edge_security_tests.rs"]
mod cloud_edge_security_tests;
#[cfg(test)]
#[path = "device_receipt_tests.rs"]
mod device_receipt_tests;
#[path = "device_receipts.rs"]
pub(crate) mod device_receipts;

const TARGETS: &str = "edge.target.v1";
const STORAGE_DEVICE_ID: &str = "client/device_id";
const STORAGE_SESSION_TARGETS_PREFIX: &str = "session_targets/";
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const DEFAULT_STABLE_CONNECTION_DURATION: Duration = Duration::from_secs(30);

/// Manages Desktop/Client outbound Cloud binding, reverse WS tunnel, and session target routing.
pub(crate) struct CloudEdgeClient {
    pub(crate) host: ScopedHostApi,
    pub(crate) runtime_profile: String,
    shared_targets: bool,
    test_net_policy: RwLock<Option<NetGuardPolicy>>,
    pub(crate) cloud_ws_bridge_enabled: bool,
    heartbeat_interval: RwLock<Duration>,
    stable_connection_duration: RwLock<Duration>,
    device_id: RwLock<String>,
    device_name: RwLock<String>,
    allow_remote_dispatch: RwLock<bool>,
    pub(crate) binding: RwLock<Option<CloudBinding>>,
    connect_lock: tokio::sync::Mutex<()>,
    tunnel_state: RwLock<String>,
    last_error: RwLock<Option<String>>,
    tunnel_task: RwLock<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) active_ws_bridges:
        Arc<RwLock<BTreeMap<String, crate::cloud_ws_bridge::ActiveWsBridge>>>,
    pub(crate) next_bridge_id: AtomicU64,
    pub(crate) paired_cloud_sessions: RwLock<BTreeMap<(String, String), String>>,
    pub(crate) dispatched_task_sessions: RwLock<BTreeMap<String, String>>,
    pub(crate) active_task_wire_relays: RwLock<
        BTreeMap<
            String,
            (
                String,
                tokio::sync::mpsc::Sender<agistack_cloud_edge_contracts::DeviceTunnelFrame>,
            ),
        >,
    >,
    pub(crate) receipt_lock: tokio::sync::Mutex<()>,
}

impl CloudEdgeClient {
    pub fn new(host: ScopedHostApi, runtime_profile: String) -> RuntimeResult<Self> {
        let default_name = std::env::var("HOSTNAME")
            .or_else(|_| std::env::var("COMPUTERNAME"))
            .unwrap_or_else(|_| format!("agistack-{runtime_profile}"));
        let initial_tunnel_state = if runtime_profile.eq_ignore_ascii_case("cloud") {
            "server_mode"
        } else {
            "disconnected"
        };
        Ok(Self {
            shared_targets: host
                .journal("agistack.cloud-edge:read")
                .is_ok_and(|j| j.shared_scheduling()),
            host,
            runtime_profile,
            test_net_policy: RwLock::new(None),
            cloud_ws_bridge_enabled: true,
            heartbeat_interval: RwLock::new(DEFAULT_HEARTBEAT_INTERVAL),
            stable_connection_duration: RwLock::new(DEFAULT_STABLE_CONNECTION_DURATION),
            device_id: RwLock::new(format!(
                "dev-{}",
                &Uuid::new_v4().simple().to_string()[..12]
            )),
            device_name: RwLock::new(default_name),
            allow_remote_dispatch: RwLock::new(true),
            binding: RwLock::new(None),
            connect_lock: Default::default(),
            tunnel_state: RwLock::new(initial_tunnel_state.into()),
            last_error: RwLock::new(None),
            tunnel_task: RwLock::new(None),
            active_ws_bridges: Arc::new(RwLock::new(BTreeMap::new())),
            next_bridge_id: AtomicU64::new(1),
            paired_cloud_sessions: RwLock::new(BTreeMap::new()),
            dispatched_task_sessions: RwLock::new(BTreeMap::new()),
            active_task_wire_relays: RwLock::new(BTreeMap::new()),
            receipt_lock: Default::default(),
        })
    }

    pub(crate) fn active_dispatched_task_count(&self) -> usize {
        self.dispatched_task_sessions
            .read()
            .map(|g| g.len())
            .unwrap_or(0)
    }

    /// Forward local `wire.*` frames matching an active Cloud-dispatched task back over the tunnel.
    pub(crate) fn forward_wire_frame(&self, topic: &str, payload: &Value) {
        let Some(sid) = payload.get("session_id").and_then(Value::as_str) else {
            return;
        };
        let relay = self
            .active_task_wire_relays
            .read()
            .ok()
            .and_then(|g| g.get(sid).cloned());
        if let Some((task_id, tx)) = relay {
            let _ = tx.try_send(
                agistack_cloud_edge_contracts::DeviceTunnelFrame::TaskWireFrame {
                    task_id,
                    topic: topic.to_string(),
                    payload: payload.clone(),
                },
            );
        }
    }

    pub(crate) fn test_net_policy(&self) -> Option<NetGuardPolicy> {
        self.test_net_policy.read().ok().and_then(|g| g.clone())
    }

    #[cfg(test)]
    pub(crate) fn set_test_net_policy(&self, policy: Option<NetGuardPolicy>) {
        if let Ok(mut g) = self.test_net_policy.write() {
            *g = policy;
        }
    }

    pub(crate) fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
            .read()
            .map(|g| *g)
            .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL)
    }

    pub(crate) fn stable_connection_duration(&self) -> Duration {
        self.stable_connection_duration
            .read()
            .map(|g| *g)
            .unwrap_or(DEFAULT_STABLE_CONNECTION_DURATION)
    }

    #[cfg(test)]
    pub(crate) fn set_tunnel_timings_for_test(&self, heartbeat: Duration, stable: Duration) {
        if let Ok(mut g) = self.heartbeat_interval.write() {
            *g = heartbeat;
        }
        if let Ok(mut g) = self.stable_connection_duration.write() {
            *g = stable;
        }
    }

    pub(crate) fn set_tunnel_state(&self, state: &str) {
        if let Ok(mut g) = self.tunnel_state.write() {
            *g = state.to_string();
        }
    }

    pub(crate) fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut g) = self.last_error.write() {
            *g = err;
        }
    }

    pub(crate) async fn prepare_http(
        &self,
        url: &str,
        timeout: Duration,
    ) -> RuntimeResult<(reqwest::Client, Url)> {
        let override_policy = self.test_net_policy();
        prepare_cloud_http(url, override_policy.as_ref(), timeout).await
    }

    pub(crate) fn inbound_execution_principal(&self) -> PrincipalContext {
        let binding = self.binding.read().ok().and_then(|g| g.clone());
        build_inbound_execution_principal(binding.as_ref())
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

    pub(crate) async fn enter_auth_required(&self, msg: String, abort_tunnel: bool) {
        if abort_tunnel {
            if let Ok(mut task) = self.tunnel_task.write() {
                if let Some(handle) = task.take() {
                    handle.abort();
                }
            }
        }
        let binding_snapshot = self.binding.write().ok().and_then(|mut g| {
            let b = g.as_mut()?;
            b.auth_required = true;
            Some(b.clone())
        });
        if let Some(binding) = binding_snapshot {
            let name = self.device_name();
            let _ = save_persisted_binding_metadata(&self.host, &binding, &name).await;
        }
        self.set_last_error(Some(msg));
        self.set_tunnel_state("auth_required");
    }

    /// Restore any previously persisted Cloud binding and auto-reconnect the reverse tunnel
    /// on Desktop / non-Cloud profiles after a clean restart.
    pub async fn restore_binding(self: &Arc<Self>) {
        if self.runtime_profile.eq_ignore_ascii_case("cloud") {
            return;
        }
        let Some((binding, persisted_name)) = load_persisted_binding(&self.host).await else {
            return;
        };
        if !persisted_name.trim().is_empty() {
            if let Ok(mut g) = self.device_name.write() {
                *g = persisted_name;
            }
        }
        let needs_reauth = binding.auth_required;
        if let Ok(mut g) = self.binding.write() {
            *g = Some(binding.clone());
        }
        if needs_reauth {
            self.set_last_error(Some(
                "cloud authentication required; please reconnect".into(),
            ));
            self.set_tunnel_state("auth_required");
            return;
        }
        self.set_last_error(None);
        self.spawn_tunnel(binding);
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
        if self.runtime_profile.eq_ignore_ascii_case("cloud") {
            return true;
        }
        self.binding.read().is_ok_and(|slot| {
            slot.as_ref()
                .is_none_or(|b| b.owner.0 == p.tenant_id && b.owner.1 == p.user_id)
        })
    }

    pub fn status(&self) -> CloudConnectionStatusDto {
        let is_cloud_profile = self.runtime_profile.eq_ignore_ascii_case("cloud");
        let binding = self.binding.read().ok().and_then(|g| g.clone());
        let tunnel_state = if is_cloud_profile {
            "server_mode".to_string()
        } else {
            self.tunnel_state
                .read()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "disconnected".into())
        };
        let last_error = self.last_error.read().ok().and_then(|g| g.clone());
        CloudConnectionStatusDto {
            runtime_profile: self.runtime_profile.clone(),
            connected: !is_cloud_profile && binding.is_some() && tunnel_state == "connected",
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

    async fn exchange_jwt_for_device_token(
        &self,
        cloud_url: &str,
        jwt: &str,
    ) -> RuntimeResult<DeviceTokenExchange> {
        let url = format!("{cloud_url}/api/v1/auth/device-tokens");
        let (client, validated_url) = self.prepare_http(&url, Duration::from_secs(15)).await?;
        let resp = client
            .post(validated_url)
            .bearer_auth(jwt)
            .json(&json!({
                "device_id": self.device_id(),
                "device_name": self.device_name(),
            }))
            .send()
            .await
            .map_err(|e| RuntimeError::Other(format!("cloud device token mint failed: {e}")))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(DeviceTokenExchange::UnsupportedFallback);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(RuntimeError::Other(format!(
                "cloud device token mint rejected ({status})"
            )));
        }
        if !status.is_success() {
            return Err(RuntimeError::Other(format!(
                "cloud device token mint failed ({status})"
            )));
        }
        let body: Value = read_response_json_strict(resp, MAX_CLOUD_JSON_BYTES)
            .await
            .map_err(|e| RuntimeError::Other(format!("invalid device token response: {e}")))?;
        let token = body
            .get("token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                RuntimeError::Other("cloud device token response missing token".into())
            })?;
        let key_id = body
            .get("key_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(DeviceTokenExchange::Minted { token, key_id })
    }

    pub async fn connect(
        self: &Arc<Self>,
        p: &PrincipalContext,
        req: ConnectCloudRequest,
    ) -> RuntimeResult<CloudConnectionStatusDto> {
        if self.runtime_profile.eq_ignore_ascii_case("cloud") {
            return Err(RuntimeError::Other(
                "outbound cloud binding is disabled on the cloud profile".into(),
            ));
        }
        let _guard = self.connect_lock.lock().await;
        if !self.owns_binding(p) {
            return Err(RuntimeError::Other(
                "cloud binding belongs to a different principal".into(),
            ));
        }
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

        let mut device_token_key_id: Option<String> = None;
        let token = if let Some(tok) = req
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if looks_like_session_jwt(tok) {
                match self.exchange_jwt_for_device_token(&cloud_url, tok).await? {
                    DeviceTokenExchange::Minted { token, key_id } => {
                        device_token_key_id = key_id;
                        token
                    }
                    DeviceTokenExchange::UnsupportedFallback => tok.to_string(),
                }
            } else {
                tok.to_string()
            }
        } else if let (Some(email), Some(password)) =
            (req.email.as_deref(), req.password.as_deref())
        {
            let login_url = format!("{cloud_url}/api/v1/auth/login");
            let (client, validated_url) = self
                .prepare_http(&login_url, Duration::from_secs(30))
                .await?;
            let login_resp = client
                .post(validated_url)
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
            let body: Value = read_response_json_strict(login_resp, MAX_CLOUD_JSON_BYTES)
                .await
                .map_err(|e| RuntimeError::Other(format!("invalid login response: {e}")))?;
            let jwt = body
                .get("token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| RuntimeError::Other("cloud login response missing token".into()))?;
            // Immediately exchange short-lived 24h JWT for a revocable long-lived `as_dev_` token.
            match self.exchange_jwt_for_device_token(&cloud_url, &jwt).await? {
                DeviceTokenExchange::Minted { token, key_id } => {
                    device_token_key_id = key_id;
                    token
                }
                DeviceTokenExchange::UnsupportedFallback => jwt,
            }
        } else {
            return Err(RuntimeError::Other(
                "connect requires either 'token' or ('email' + 'password')".into(),
            ));
        };

        // Verify identity against Cloud /api/v1/auth/me through SSRF-guarded pinned HTTP client.
        let me_url = format!("{cloud_url}/api/v1/auth/me");
        let (me_client, validated_me_url) =
            self.prepare_http(&me_url, Duration::from_secs(30)).await?;
        let me_resp = me_client
            .get(validated_me_url)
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
        let me: Value = read_response_json_strict(me_resp, MAX_CLOUD_JSON_BYTES)
            .await
            .unwrap_or(Value::Null);
        if me
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("viewer"))
        {
            return Err(RuntimeError::Other(
                "viewer role is not permitted to bind a cloud-edge device".into(),
            ));
        }
        let user_email = me.get("email").and_then(Value::as_str).map(str::to_string);
        let tenant_id = me
            .get("tenant_id")
            .and_then(Value::as_str)
            .map(str::to_string);

        let user_id = me["user_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RuntimeError::Other("cloud identity unavailable".into()))?;
        let owner = tenant_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RuntimeError::Other("cloud tenant unavailable".into()))?;
        let scope = json!([
            cloud_url,
            me["project_id"],
            owner,
            user_id,
            self.device_id()
        ])
        .to_string();

        let binding = CloudBinding {
            user_id: user_id.into(),
            owner: (p.tenant_id.clone(), p.user_id.clone()),
            owner_role: p.role.clone(),
            owner_permissions: p.permissions.clone(),
            scope,
            cloud_url,
            token,
            user_email,
            tenant_id,
            device_token_key_id,
            auth_required: false,
        };

        save_persisted_binding(&self.host, &binding, &self.device_name()).await?;

        if let Ok(mut g) = self.binding.write() {
            *g = Some(binding.clone());
        }
        self.set_last_error(None);
        self.spawn_tunnel(binding);
        Ok(self.status())
    }

    fn abort_background_tasks(&self) {
        if let Ok(mut task) = self.tunnel_task.write() {
            if let Some(handle) = task.take() {
                handle.abort();
            }
        }
        if let Ok(mut bridges) = self.active_ws_bridges.write() {
            for (_, bridge) in std::mem::take(&mut *bridges) {
                bridge.cancel.cancel();
            }
        }
    }

    /// Clean host/plugin disposal: aborts background tunnel & WS bridge tasks while
    /// PRESERVING persisted binding metadata and vault secrets for auto-restore on restart.
    pub async fn shutdown(&self) {
        self.abort_background_tasks();
        if !self.runtime_profile.eq_ignore_ascii_case("cloud") {
            self.set_tunnel_state("disconnected");
        }
    }

    /// Explicit user disconnect: aborts tasks, best-effort revokes Cloud device token,
    /// clears in-memory binding, and deletes persisted binding + vault secret.
    pub async fn disconnect(&self) -> CloudConnectionStatusDto {
        self.abort_background_tasks();
        let prev = self.binding.write().ok().and_then(|mut g| g.take());
        self.set_tunnel_state("disconnected");
        self.set_last_error(None);

        if let Some(b) = prev {
            let revoke_url = match b.device_token_key_id.as_deref() {
                Some(key_id) if !key_id.is_empty() => {
                    format!("{}/api/v1/auth/device-tokens/{key_id}", b.cloud_url)
                }
                _ => format!(
                    "{}/api/v1/auth/devices/{}/tokens",
                    b.cloud_url,
                    self.device_id()
                ),
            };
            if let Ok((client, validated_url)) =
                self.prepare_http(&revoke_url, Duration::from_secs(5)).await
            {
                let _ = client
                    .delete(validated_url)
                    .bearer_auth(&b.token)
                    .send()
                    .await;
            }
        }

        delete_persisted_binding(&self.host).await;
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
}

enum DeviceTokenExchange {
    Minted {
        token: String,
        key_id: Option<String>,
    },
    UnsupportedFallback,
}

fn looks_like_session_jwt(token: &str) -> bool {
    if token.starts_with("as_sk_") || token.starts_with("as_dev_") {
        return false;
    }
    let parts: Vec<&str> = token.split('.').collect();
    (parts.len() == 2 || parts.len() == 3)
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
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

#[path = "cloud_proxy.rs"]
mod proxy;

pub(crate) type SharedCloudEdgeClient = Arc<CloudEdgeClient>;
