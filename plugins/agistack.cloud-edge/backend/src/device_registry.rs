//! Tenant- and user-scoped logged-in device registry and live reverse-tunnel hub (Goal 3).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_cloud_edge_contracts::{
    DeviceKind, DevicePresenceRequest, DeviceStatus, DeviceTunnelFrame, UserDeviceDto,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::json;
use tokio::sync::{mpsc, Notify};

mod record;
pub(crate) mod shared;

use record::{LocalSend, PersistedDeviceRecord};

use crate::relay::{DeviceTunnelRelayPort, RelayedTunnelFrame};

pub const TOPIC_DEVICE_CHANGED: &str = "cloud_edge.device.changed";
pub(crate) const MIN_HEARTBEAT_TTL_SECS: u64 = 15;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DeviceKey {
    pub tenant_id: String,
    pub user_id: String,
    pub device_id: String,
}

impl DeviceKey {
    pub fn new(tenant_id: &str, user_id: &str, device_id: &str) -> Self {
        Self {
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
        }
    }

    fn storage_key(&self) -> String {
        format!("devices/{}/{}", self.user_id, self.device_id)
    }

    fn user_prefix(user_id: &str) -> String {
        format!("devices/{user_id}/")
    }
}

struct LiveTunnel {
    wake: Arc<Notify>,
    connection_id: String,
    tx: mpsc::Sender<DeviceTunnelFrame>,
}

struct Presence {
    dto: UserDeviceDto,
    tunnel: Option<LiveTunnel>,
    principal: PrincipalContext,
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other("device registry unavailable".into())
}

/// A device's presence and its current sender are replaced together. Removing
/// the sender wakes the old socket, including when the peer has gone silent.
pub(crate) struct DeviceRegistry {
    host: ScopedHostApi,
    shared: bool,
    devices: RwLock<BTreeMap<DeviceKey, Presence>>,
    writes: tokio::sync::Mutex<()>,
    relay: Option<Arc<dyn DeviceTunnelRelayPort>>,
}

pub(crate) struct TunnelDeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub kind: DeviceKind,
    pub platform: String,
    pub arch: String,
    pub app_version: String,
    pub capabilities: Vec<String>,
    pub workspaces: Vec<String>,
}

impl DeviceRegistry {
    pub(crate) fn heartbeat_ttl_secs(&self) -> u64 {
        self.host
            .settings_get()
            .get("heartbeat_ttl_secs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(45)
            .clamp(MIN_HEARTBEAT_TTL_SECS, 600)
    }

    pub fn new(host: ScopedHostApi) -> Self {
        Self {
            shared: host
                .journal("agistack.cloud-edge:read")
                .is_ok_and(|journal| journal.shared_scheduling()),
            host,
            devices: RwLock::new(BTreeMap::new()),
            writes: tokio::sync::Mutex::new(()),
            relay: None,
        }
    }

    pub fn with_tunnel_relay(mut self, relay: Arc<dyn DeviceTunnelRelayPort>) -> Self {
        self.relay = Some(relay);
        self
    }

    pub async fn register_tunnel_device(
        &self,
        principal: &PrincipalContext,
        info: TunnelDeviceInfo,
        connection_id: String,
        tx: mpsc::Sender<DeviceTunnelFrame>,
    ) -> RuntimeResult<UserDeviceDto> {
        if !valid_id(&info.device_id)
            || info.device_id.starts_with("web-")
            || info.kind == DeviceKind::Web
        {
            return Err(RuntimeError::Other("invalid tunnel device".into()));
        }
        let now = now_ms();
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, &info.device_id);
        let dto = UserDeviceDto {
            device_id: info.device_id,
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            device_name: info.device_name,
            kind: info.kind,
            platform: info.platform,
            arch: info.arch,
            app_version: info.app_version,
            capabilities: info.capabilities,
            workspaces: info.workspaces,
            status: DeviceStatus::Online,
            connected_at_ms: now,
            last_seen_at_ms: now,
            active_tasks: 0,
        };
        self.register(
            principal,
            key,
            dto,
            Some(LiveTunnel {
                connection_id,
                tx,
                wake: Arc::new(Notify::new()),
            }),
        )
        .await
    }

    pub async fn record_web_presence(
        &self,
        principal: &PrincipalContext,
        req: DevicePresenceRequest,
    ) -> RuntimeResult<UserDeviceDto> {
        // Browser heartbeats may neither replace a desktop nor advertise
        // the ability to run commands. Keep the two namespaces disjoint.
        if !valid_id(&req.device_id) || req.device_id.strip_prefix("web-").is_none_or(str::is_empty)
        {
            return Err(RuntimeError::Other("invalid web device id".into()));
        }
        let now = now_ms();
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, &req.device_id);
        let dto = UserDeviceDto {
            device_id: req.device_id,
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            device_name: if req.device_name.trim().is_empty() {
                "Web Browser".into()
            } else {
                req.device_name
            },
            kind: DeviceKind::Web,
            platform: if req.platform.trim().is_empty() {
                "web".into()
            } else {
                req.platform
            },
            arch: req.arch,
            app_version: req.app_version,
            capabilities: Vec::new(),
            workspaces: Vec::new(),
            status: DeviceStatus::Online,
            connected_at_ms: now,
            last_seen_at_ms: now,
            active_tasks: 0,
        };
        self.register(principal, key, dto, None).await
    }

    async fn register(
        &self,
        principal: &PrincipalContext,
        key: DeviceKey,
        mut dto: UserDeviceDto,
        tunnel: Option<LiveTunnel>,
    ) -> RuntimeResult<UserDeviceDto> {
        // Serialize durable writes, but never block routing or heartbeats on
        // storage I/O. A browser refresh preserves its original connection.
        let writer = self.writes.lock().await;
        if tunnel.is_none() {
            if let Some(prior) = self.devices.read().map_err(|_| unavailable())?.get(&key) {
                dto.connected_at_ms = prior.dto.connected_at_ms;
            }
        }
        let (owner_replica_id, owner_connection_id) = match self.relay.as_ref() {
            Some(relay) => (
                Some(relay.replica_id().to_string()),
                tunnel.as_ref().map(|t| t.connection_id.clone()),
            ),
            None => (None, None),
        };
        let record = PersistedDeviceRecord {
            dto: dto.clone(),
            owner_replica_id,
            owner_connection_id,
        };
        self.host
            .storage_set(&key.tenant_id, &key.storage_key(), json!(record))
            .await?;
        self.devices.write().map_err(|_| unavailable())?.insert(
            key,
            Presence {
                principal: principal.clone(),
                dto: dto.clone(),
                tunnel,
            },
        );
        drop(writer);
        self.publish_device_changed(principal, &dto).await;
        Ok(dto)
    }

    pub fn record_heartbeat(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection_id: &str,
        active_tasks: usize,
    ) -> bool {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let Ok(mut devices) = self.devices.write() else {
            return false;
        };
        let Some(dev) = devices.get_mut(&key) else {
            return false;
        };
        if !dev
            .tunnel
            .as_ref()
            .is_some_and(|t| t.connection_id == connection_id && !t.tx.is_closed())
        {
            return false;
        }
        dev.dto.last_seen_at_ms = now_ms();
        dev.dto.active_tasks = active_tasks;
        dev.dto.status = if active_tasks > 0 {
            DeviceStatus::Busy
        } else {
            DeviceStatus::Online
        };
        true
    }

    pub async fn disconnect_tunnel(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection_id: &str,
    ) {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        self.remove_if(&key, |d| {
            d.tunnel
                .as_ref()
                .is_some_and(|t| t.connection_id == connection_id)
        })
        .await;
    }

    async fn remove_if(&self, key: &DeviceKey, condition: impl FnOnce(&Presence) -> bool) -> bool {
        let writer = self.writes.lock().await;
        let Some(mut device) = self.devices.write().ok().and_then(|mut devices| {
            if devices.get(key).is_some_and(condition) {
                devices.remove(key)
            } else {
                None
            }
        }) else {
            return false;
        };
        let removed_connection_id = device.tunnel.as_ref().map(|t| t.connection_id.clone());
        drop(device.tunnel);
        if let Some(relay) = self.relay.as_ref() {
            let still_owns = match self
                .host
                .storage_get(&key.tenant_id, &key.storage_key())
                .await
            {
                Ok(Some(value)) => serde_json::from_value::<PersistedDeviceRecord>(value)
                    .map(|existing| {
                        existing.is_owned_by(relay.replica_id(), removed_connection_id.as_deref())
                    })
                    .unwrap_or(false),
                Ok(None) => false,
                Err(_) => {
                    tracing::warn!("could not verify persisted device ownership before disconnect");
                    false
                }
            };
            if !still_owns {
                return true;
            }
        }
        device.dto.status = DeviceStatus::Offline;
        device.dto.active_tasks = 0;
        let (owner_replica_id, owner_connection_id) = match self.relay.as_ref() {
            Some(relay) => (Some(relay.replica_id().to_string()), removed_connection_id),
            None => (None, None),
        };
        let record = PersistedDeviceRecord {
            dto: device.dto.clone(),
            owner_replica_id,
            owner_connection_id,
        };
        // A peer may have forgotten or replaced this device. A stale socket
        // closing must not recreate history or overwrite a newer heartbeat.
        if !self.shared
            && device.dto.kind != DeviceKind::Web
            && self
                .host
                .storage_set(&key.tenant_id, &key.storage_key(), json!(record))
                .await
                .is_err()
        {
            tracing::warn!("could not save disconnected device metadata");
        }
        drop(writer);
        self.publish_device_changed(&device.principal, &device.dto)
            .await;
        true
    }

    pub async fn forget_device(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
    ) -> RuntimeResult<bool> {
        if !valid_id(device_id) {
            return Err(RuntimeError::Other("invalid device id".into()));
        }
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let writer = self.writes.lock().await;
        let persisted = self
            .host
            .storage_delete(&principal.tenant_id, &key.storage_key())
            .await?;
        let removed = self
            .devices
            .write()
            .map_err(|_| unavailable())?
            .remove(&key);
        drop(writer);
        let existed = removed.is_some() || persisted;
        if existed {
            let _ = self
                .host
                .events_publish(
                    principal,
                    TOPIC_DEVICE_CHANGED,
                    json!({
                        "action": "forgotten",
                        "device_id": device_id,
                    }),
                )
                .await;
        }
        Ok(existed)
    }

    /// Derive browser presence from the last persisted heartbeat. When shared
    /// journal scheduling is active, `visible_devices` overlays live leases;
    /// otherwise a cross-replica relay preserves peer-persisted online status
    /// while non-relayed hosts require a live local tunnel.
    pub async fn list_for_principal(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<UserDeviceDto>> {
        let mut by_id = BTreeMap::new();
        let prefix = DeviceKey::user_prefix(&principal.user_id);
        let ttl_ms = self.heartbeat_ttl_secs() * 1000;
        let now = now_ms();
        for key in self
            .host
            .storage_list(&principal.tenant_id, &prefix)
            .await?
        {
            let Some(value) = self.host.storage_get(&principal.tenant_id, &key).await? else {
                continue;
            };
            let Ok(mut record) = serde_json::from_value::<PersistedDeviceRecord>(value) else {
                continue;
            };
            if record.dto.tenant_id != principal.tenant_id
                || record.dto.user_id != principal.user_id
                || key.strip_prefix(&prefix) != Some(record.dto.device_id.as_str())
            {
                continue;
            }
            if record.dto.kind == DeviceKind::Web {
                if !record.dto.device_id.starts_with("web-")
                    || now.saturating_sub(record.dto.last_seen_at_ms) >= ttl_ms
                {
                    record.dto.status = DeviceStatus::Offline;
                }
                record.dto.active_tasks = 0;
            } else if self.shared || self.relay.is_none() {
                record.dto.status = DeviceStatus::Offline;
                record.dto.active_tasks = 0;
            }
            by_id.insert(record.dto.device_id.clone(), record);
        }
        // Shared hosts overlay the current journal leases in visible_devices.
        // A cached sender can outlive its lease until the next relay tick.
        if self.shared {
            return Ok(by_id.into_values().map(|record| record.dto).collect());
        }
        for (k, device) in self.devices.read().map_err(|_| unavailable())?.iter() {
            if device.dto.kind != DeviceKind::Web
                && k.tenant_id == principal.tenant_id
                && k.user_id == principal.user_id
            {
                let mut dto = device.dto.clone();
                if let Some(tunnel) = device.tunnel.as_ref().filter(|t| t.tx.is_closed()) {
                    let peer_online = self.relay.as_ref().is_some_and(|relay| {
                        by_id.get(&k.device_id).is_some_and(|persisted| {
                            persisted.is_online()
                                && !persisted.matches_local_connection(
                                    relay.replica_id(),
                                    Some(tunnel.connection_id.as_str()),
                                )
                        })
                    });
                    if peer_online {
                        continue;
                    }
                    dto.status = DeviceStatus::Offline;
                    dto.active_tasks = 0;
                }
                by_id.insert(
                    k.device_id.clone(),
                    PersistedDeviceRecord {
                        dto,
                        owner_replica_id: None,
                        owner_connection_id: None,
                    },
                );
            }
        }
        Ok(by_id.into_values().map(|record| record.dto).collect())
    }

    pub fn has_tunnel(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection: Option<&str>,
    ) -> bool {
        self.tunnel_waker(principal, device_id, connection)
            .is_some()
    }

    pub fn tunnel_waker(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection: Option<&str>,
    ) -> Option<Arc<Notify>> {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        self.devices
            .read()
            .ok()?
            .get(&key)?
            .tunnel
            .as_ref()
            .filter(|t| !t.tx.is_closed() && connection.is_none_or(|id| id == t.connection_id))
            .map(|t| Arc::clone(&t.wake))
    }

    fn local_presence(&self, key: &DeviceKey) -> RuntimeResult<Option<bool>> {
        let devices = self.devices.read().map_err(|_| unavailable())?;
        let Some(dev) = devices.get(key) else {
            return Ok(None);
        };
        if dev.dto.kind == DeviceKind::Web {
            return Ok(Some(false));
        }
        if let Some(tunnel) = dev.tunnel.as_ref() {
            return Ok((!tunnel.tx.is_closed()).then_some(true));
        }
        if self.relay.is_none() {
            return Ok(Some(false));
        }
        Ok(Some(matches!(
            dev.dto.status,
            DeviceStatus::Online | DeviceStatus::Busy
        )))
    }

    async fn persisted_online_record(
        &self,
        principal: &PrincipalContext,
        key: &DeviceKey,
    ) -> RuntimeResult<Option<PersistedDeviceRecord>> {
        let Some(value) = self
            .host
            .storage_get(&principal.tenant_id, &key.storage_key())
            .await?
        else {
            return Ok(None);
        };
        let Ok(record) = serde_json::from_value::<PersistedDeviceRecord>(value) else {
            return Ok(None);
        };
        if record.dto.tenant_id == principal.tenant_id
            && record.dto.user_id == principal.user_id
            && record.dto.device_id == key.device_id
            && record.dto.kind != DeviceKind::Web
            && record.is_online()
        {
            Ok(Some(record))
        } else {
            Ok(None)
        }
    }

    /// Returns `true` when `device_id` has a live local tunnel on this replica or,
    /// when a cross-replica relay is configured, online presence persisted by a peer replica.
    pub async fn has_online_presence(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
    ) -> RuntimeResult<bool> {
        if !valid_id(device_id) {
            return Ok(false);
        }
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        if let Some(local) = self.local_presence(&key)? {
            return Ok(local);
        }
        let Some(relay) = self.relay.as_ref() else {
            return Ok(false);
        };
        let Some(record) = self.persisted_online_record(principal, &key).await? else {
            return Ok(false);
        };
        Ok(record.owner_replica_id.as_deref() != Some(relay.replica_id()))
    }

    fn try_send_local(
        &self,
        key: &DeviceKey,
        connection: Option<&str>,
        frame: DeviceTunnelFrame,
    ) -> RuntimeResult<LocalSend> {
        let devices = self.devices.read().map_err(|_| unavailable())?;
        let Some(tunnel) = devices
            .get(key)
            .and_then(|d| d.tunnel.as_ref())
            .filter(|t| connection.is_none_or(|id| id == t.connection_id))
        else {
            return Ok(LocalSend::Missing(frame));
        };
        match tunnel.tx.try_send(frame) {
            Ok(()) => Ok(LocalSend::Delivered),
            Err(mpsc::error::TrySendError::Full(_)) => Ok(LocalSend::Full),
            Err(mpsc::error::TrySendError::Closed(frame)) => Ok(LocalSend::Closed(frame)),
        }
    }

    pub async fn send_to_device(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection: Option<&str>,
        frame: DeviceTunnelFrame,
    ) -> RuntimeResult<()> {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let frame = match self.try_send_local(&key, connection, frame)? {
            LocalSend::Delivered => return Ok(()),
            LocalSend::Full => {
                return Err(RuntimeError::Other("device delivery unavailable".into()));
            }
            LocalSend::Closed(frame) => {
                if connection.is_some() || self.relay.is_none() {
                    return Err(RuntimeError::Other("device delivery unavailable".into()));
                }
                frame
            }
            LocalSend::Missing(frame) => {
                if connection.is_some() || self.relay.is_none() {
                    return Err(RuntimeError::Other("target device offline".into()));
                }
                frame
            }
        };
        let Some(relay) = self.relay.as_ref() else {
            return Err(RuntimeError::Other("target device offline".into()));
        };
        if !valid_id(device_id) {
            return Err(RuntimeError::Other("target device offline".into()));
        }
        let persisted = self.persisted_online_record(principal, &key).await?;
        // A local tunnel may have registered on this replica concurrently while
        // checking storage; deliver locally rather than publishing to the relay
        // (where self-echo suppression would drop the frame).
        let frame = match self.try_send_local(&key, None, frame)? {
            LocalSend::Delivered => return Ok(()),
            LocalSend::Full => {
                return Err(RuntimeError::Other("device delivery unavailable".into()));
            }
            LocalSend::Closed(frame) | LocalSend::Missing(frame) => frame,
        };
        let Some(record) = persisted else {
            return Err(RuntimeError::Other("target device offline".into()));
        };
        if record.owner_replica_id.as_deref() == Some(relay.replica_id()) {
            return Err(RuntimeError::Other("target device offline".into()));
        }
        relay
            .publish(&principal.tenant_id, &principal.user_id, device_id, frame)
            .await
    }

    /// Delivers a peer-relayed frame strictly to a live local tunnel on this replica.
    /// Ignores frames originating from `local_replica_id` and never re-publishes to the relay.
    pub(crate) fn deliver_relayed_frame(
        &self,
        local_replica_id: &str,
        relayed: RelayedTunnelFrame,
    ) -> bool {
        if relayed.origin_replica_id == local_replica_id {
            return false;
        }
        let key = DeviceKey::new(
            &relayed.tenant_id,
            &relayed.user_id,
            &relayed.target_device_id,
        );
        let Ok(devices) = self.devices.read() else {
            return false;
        };
        let Some(tunnel) = devices
            .get(&key)
            .and_then(|d| d.tunnel.as_ref())
            .filter(|t| !t.tx.is_closed())
        else {
            return false;
        };
        match tunnel.tx.try_send(relayed.frame) {
            Ok(()) => true,
            Err(_) => {
                tracing::warn!(
                    tenant_id = %relayed.tenant_id,
                    device_id = %relayed.target_device_id,
                    "dropped relayed device tunnel frame because local tunnel is unavailable"
                );
                false
            }
        }
    }

    pub async fn reap_stale(&self, ttl_secs: u64) -> usize {
        let cutoff = now_ms().saturating_sub(ttl_secs.saturating_mul(1000));
        let expired = |device: &Presence| {
            device.dto.last_seen_at_ms < cutoff
                || device.tunnel.as_ref().is_some_and(|t| t.tx.is_closed())
        };
        let stale: Vec<_> = self
            .devices
            .read()
            .map(|devices| {
                devices
                    .iter()
                    .filter(|(_, d)| expired(d))
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut count = 0;
        for key in stale {
            // A heartbeat or replacement may have arrived while persisting
            // an earlier device. Decide again under the same lock as removal.
            count += usize::from(self.remove_if(&key, expired).await);
        }
        count
    }

    #[cfg(test)]
    pub(crate) fn backdate_last_seen_for_test(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        ts_ms: u64,
    ) {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        if let Ok(mut guard) = self.devices.write() {
            if let Some(dev) = guard.get_mut(&key) {
                dev.dto.last_seen_at_ms = ts_ms;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn connection_id_for_test(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
    ) -> Option<String> {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        self.devices.read().ok().and_then(|g| {
            g.get(&key)
                .and_then(|p| p.tunnel.as_ref())
                .map(|t| t.connection_id.clone())
        })
    }

    async fn publish_device_changed(&self, principal: &PrincipalContext, dto: &UserDeviceDto) {
        let _ = self
            .host
            .events_publish(principal, TOPIC_DEVICE_CHANGED, json!({ "device": dto }))
            .await;
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) type SharedDeviceRegistry = Arc<DeviceRegistry>;

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
