//! Desktop / Client-side Cloud connection, persisted binding restore, session target routing,
//! SSRF-guarded HTTP helpers, and clean shutdown vs explicit disconnect.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_cloud_edge_contracts::{
    CloudConnectionStatusDto, ConnectCloudRequest, ExecutionTarget,
};
use agistack_harness::event_contracts::{TOPIC_AGENT_CMD_CANCEL, TOPIC_AGENT_CMD_SEND};
use agistack_net_guard::url::Url;
use agistack_net_guard::{read_response_json_strict, validate_url_static, NetGuardPolicy};
use agistack_plugin_sdk::native::journal::ScopedJournal;
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::binding_store::{
    build_inbound_execution_principal, build_net_guard_policy, delete_persisted_binding, endpoint,
    load_persisted_binding, load_session_target, looks_like_session_jwt, map_net_guard_err,
    prepare_cloud_http, save_persisted_binding, save_persisted_binding_metadata,
    save_session_target, CloudBinding, MAX_CLOUD_JSON_BYTES,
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

#[derive(Default)]
pub(crate) struct Connection {
    pub(crate) generation: u64,
    pub(crate) task: Option<tokio::task::JoinHandle<()>>,
}

impl Connection {
    pub(crate) async fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            // A replaced task may still be completing a synchronous write.
            // Wait for it to exit before publishing a new connection state.
            let _ = task.await;
        }
    }
}

const STORAGE_DEVICE_ID: &str = "client/device_id";
// Leave room for a delayed renewal even with the shortest server lease.
pub(crate) const DEFAULT_HEARTBEAT_INTERVAL: Duration =
    Duration::from_secs(crate::device_registry::MIN_HEARTBEAT_TTL_SECS / 3);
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
    pub(crate) connection: tokio::sync::Mutex<Connection>,
    tunnel_state: RwLock<(String, Option<String>)>,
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
            shared_targets: host.journal("agistack.cloud-edge:read").is_ok_and(|j| {
                j.shared_scheduling() || runtime_profile.eq_ignore_ascii_case("cloud")
            }),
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
            connection: Default::default(),
            tunnel_state: RwLock::new((initial_tunnel_state.into(), None)),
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

    pub(crate) fn set_tunnel_state(&self, state: &str, error: Option<String>) {
        if let Ok(mut g) = self.tunnel_state.write() {
            *g = (state.to_string(), error);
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

    pub async fn init_identity(&self) -> RuntimeResult<()> {
        let invalid = || RuntimeError::Other("device identity unavailable".into());
        let saved = self.host.storage_get("default", STORAGE_DEVICE_ID).await?;
        let id = match saved {
            Some(Value::String(id))
                if crate::device_registry::valid_id(&id) && !id.starts_with("web-") =>
            {
                id
            }
            Some(_) => return Err(invalid()),
            None => {
                let id = crate::binding_store::previous_device_id(&self.host)
                    .await?
                    .unwrap_or_else(|| self.device_id());
                self.host
                    .storage_set("default", STORAGE_DEVICE_ID, json!(id))
                    .await?;
                id
            }
        };
        *self.device_id.write().map_err(|_| invalid())? = id;
        Ok(())
    }

    pub(crate) async fn enter_auth_required(&self, msg: String, abort_tunnel: bool) {
        if abort_tunnel {
            let mut connection = self.connection.lock().await;
            connection.generation = connection.generation.wrapping_add(1);
            connection.stop().await;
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
        self.set_tunnel_state("auth_required", Some(msg));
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
        let mut connection = self.connection.lock().await;
        connection.generation = connection.generation.wrapping_add(1);
        connection.stop().await;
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
            self.set_tunnel_state(
                "auth_required",
                Some("cloud authentication required; please reconnect".into()),
            );
            return;
        }
        self.set_tunnel_state("connecting", None);
        connection.task = Some(tokio::spawn(
            Arc::clone(self).run_tunnel_loop(binding, self.heartbeat_interval()),
        ));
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
        let binding = self
            .binding
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (state, last_error) = self
            .tunnel_state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let tunnel_state = if is_cloud_profile {
            "server_mode".to_string()
        } else {
            state
        };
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
        journal: Option<&ScopedJournal>,
    ) -> RuntimeResult<ExecutionTarget> {
        load_session_target(
            &self.host,
            self.shared_targets,
            tenant_id,
            session_id,
            journal,
        )
        .await
    }

    pub async fn set_session_target(
        &self,
        tenant_id: &str,
        session_id: &str,
        target: ExecutionTarget,
        journal: RuntimeResult<ScopedJournal>,
    ) -> RuntimeResult<ExecutionTarget> {
        save_session_target(
            &self.host,
            self.shared_targets,
            tenant_id,
            session_id,
            target,
            journal,
        )
        .await
    }

    async fn exchange_jwt_for_device_token(
        &self,
        cloud_url: &str,
        jwt: &str,
        device_name: &str,
    ) -> RuntimeResult<DeviceTokenExchange> {
        let url = format!("{cloud_url}/api/v1/auth/device-tokens");
        let (client, validated_url) = self.prepare_http(&url, Duration::from_secs(15)).await?;
        let resp = client
            .post(validated_url)
            .bearer_auth(jwt)
            .json(&json!({
                "device_id": self.device_id(),
                "device_name": device_name,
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
        let raw_url = req.cloud_url.trim();
        if raw_url.is_empty() {
            return Err(RuntimeError::Other("cloud_url must not be empty".into()));
        }
        let static_policy =
            build_net_guard_policy(self.test_net_policy().as_ref(), Duration::from_secs(30));
        validate_url_static(raw_url, &static_policy).map_err(map_net_guard_err)?;
        let cloud_url = endpoint(raw_url)?;

        let generation = {
            let mut connection = self.connection.lock().await;
            if self.runtime_profile.eq_ignore_ascii_case("cloud") || !self.owns_binding(p) {
                return Err(RuntimeError::Other("cloud binding denied".into()));
            }
            connection.generation = connection.generation.wrapping_add(1);
            connection.generation
        };

        // A failed startup write must never allow a transient ID to be paired.
        self.init_identity().await?;
        let requested_name = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let effective_name = requested_name.clone().unwrap_or_else(|| self.device_name());

        let mut device_token_key_id: Option<String> = None;
        let token = if let Some(tok) = req
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if looks_like_session_jwt(tok) {
                match self
                    .exchange_jwt_for_device_token(&cloud_url, tok, &effective_name)
                    .await?
                {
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
                .map_err(|_| RuntimeError::Other("cloud login failed".into()))?;
            if !login_resp.status().is_success() {
                return Err(RuntimeError::Other(format!(
                    "cloud login rejected ({})",
                    login_resp.status()
                )));
            }
            let body: Value = read_response_json_strict(login_resp, MAX_CLOUD_JSON_BYTES)
                .await
                .map_err(|_| RuntimeError::Other("invalid login response".into()))?;
            let jwt = body
                .get("token")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| RuntimeError::Other("cloud login response missing token".into()))?;
            // Immediately exchange short-lived 24h JWT for a revocable long-lived `as_dev_` token.
            match self
                .exchange_jwt_for_device_token(&cloud_url, &jwt, &effective_name)
                .await?
            {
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
            .map_err(|_| RuntimeError::Other("cloud auth verify failed".into()))?;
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
        save_persisted_binding(&self.host, &binding, &effective_name).await?;
        connection.stop().await;
        {
            let mut current = self.binding.write().unwrap_or_else(|e| e.into_inner());
            self.set_tunnel_state("connecting", None);
            if let Some(name) = requested_name {
                *self.device_name.write().unwrap_or_else(|e| e.into_inner()) = name;
            }
            *current = Some(binding.clone());
        }
        connection.task = Some(tokio::spawn(
            Arc::clone(self).run_tunnel_loop(binding, self.heartbeat_interval()),
        ));
        Ok(self.status())
    }

    fn cancel_ws_bridges(&self) {
        if let Ok(mut bridges) = self.active_ws_bridges.write() {
            for (_, bridge) in std::mem::take(&mut *bridges) {
                bridge.cancel.cancel();
            }
        }
    }

    /// Clean host/plugin disposal: aborts background tunnel & WS bridge tasks while
    /// PRESERVING persisted binding metadata and vault secrets for auto-restore on restart.
    pub async fn shutdown(&self) {
        let mut connection = self.connection.lock().await;
        connection.generation = connection.generation.wrapping_add(1);
        connection.stop().await;
        self.cancel_ws_bridges();
        if !self.runtime_profile.eq_ignore_ascii_case("cloud") {
            self.set_tunnel_state("disconnected", None);
        }
    }

    /// Explicit user disconnect: aborts tasks, best-effort revokes Cloud device token,
    /// clears in-memory binding, and deletes persisted binding + vault secret when this
    /// host is the current non-Cloud owner.
    pub async fn disconnect(&self) -> CloudConnectionStatusDto {
        let prev = {
            let mut connection = self.connection.lock().await;
            connection.generation = connection.generation.wrapping_add(1);
            connection.stop().await;
            self.cancel_ws_bridges();
            let mut current = self.binding.write().unwrap_or_else(|e| e.into_inner());
            let prev = current.take();
            if !self.runtime_profile.eq_ignore_ascii_case("cloud") {
                self.set_tunnel_state("disconnected", None);
            }
            prev
        };

        // Shutdown also drains unbound Cloud hosts and retired generations.
        // Only the active device writer can clear the shared vault entry.
        if !self.runtime_profile.eq_ignore_ascii_case("cloud") && self.host.is_current() {
            if let Some(b) = prev {
                let should_revoke = b
                    .device_token_key_id
                    .as_deref()
                    .is_some_and(|k| !k.is_empty())
                    || b.token.starts_with("as_dev_");
                if should_revoke {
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
            }
            delete_persisted_binding(&self.host).await;
        }
        self.status()
    }

    #[cfg(test)]
    pub(crate) fn spawn_tunnel(self: &Arc<Self>, binding: CloudBinding) {
        let client = Arc::clone(self);
        let hb = self.heartbeat_interval();
        let handle = tokio::spawn(async move {
            client.run_tunnel_loop(binding, hb).await;
        });
        if let Ok(mut conn) = self.connection.try_lock() {
            if let Some(prev) = conn.task.replace(handle) {
                prev.abort();
            }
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
