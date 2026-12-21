//! Tenant- and user-scoped logged-in device registry and live reverse-tunnel hub (Goal 3).

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_cloud_edge_contracts::{
    DeviceKind, DevicePresenceRequest, DeviceStatus, DeviceTunnelFrame, UserDeviceDto,
};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const TOPIC_DEVICE_CHANGED: &str = "cloud_edge.device.changed";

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

pub(crate) struct LiveTunnel {
    pub connection_id: String,
    pub tx: mpsc::Sender<DeviceTunnelFrame>,
    pub close_token: CancellationToken,
}

/// Manages durable user devices + live reverse-tunnel channels.
pub(crate) struct DeviceRegistry {
    host: ScopedHostApi,
    devices: RwLock<BTreeMap<DeviceKey, UserDeviceDto>>,
    tunnels: RwLock<BTreeMap<DeviceKey, LiveTunnel>>,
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
    pub fn new(host: ScopedHostApi) -> Self {
        Self {
            host,
            devices: RwLock::new(BTreeMap::new()),
            tunnels: RwLock::new(BTreeMap::new()),
        }
    }

    pub async fn register_tunnel_device(
        &self,
        principal: &PrincipalContext,
        info: TunnelDeviceInfo,
        connection_id: String,
        tx: mpsc::Sender<DeviceTunnelFrame>,
        close_token: CancellationToken,
    ) -> RuntimeResult<UserDeviceDto> {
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
        if let Ok(mut guard) = self.devices.write() {
            guard.insert(key.clone(), dto.clone());
        }
        let replaced = self.tunnels.write().ok().and_then(|mut guard| {
            guard.insert(
                key.clone(),
                LiveTunnel {
                    connection_id: connection_id.clone(),
                    tx,
                    close_token,
                },
            )
        });
        if let Some(prev) = replaced {
            if prev.connection_id != connection_id {
                prev.close_token.cancel();
            }
        }
        self.persist_device(&key, &dto).await;
        self.publish_device_changed(principal, &dto).await;
        Ok(dto)
    }

    pub async fn record_web_presence(
        &self,
        principal: &PrincipalContext,
        req: DevicePresenceRequest,
    ) -> RuntimeResult<UserDeviceDto> {
        let now = now_ms();
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, &req.device_id);
        let connected_at = self
            .devices
            .read()
            .ok()
            .and_then(|g| g.get(&key).map(|d| d.connected_at_ms))
            .unwrap_or(now);
        let dto = UserDeviceDto {
            device_id: req.device_id,
            tenant_id: principal.tenant_id.clone(),
            user_id: principal.user_id.clone(),
            device_name: if req.device_name.trim().is_empty() {
                "Web Browser".into()
            } else {
                req.device_name
            },
            kind: req.kind,
            platform: if req.platform.trim().is_empty() {
                "web".into()
            } else {
                req.platform
            },
            arch: req.arch,
            app_version: req.app_version,
            capabilities: req.capabilities,
            workspaces: req.workspaces,
            status: DeviceStatus::Online,
            connected_at_ms: connected_at,
            last_seen_at_ms: now,
            active_tasks: 0,
        };
        if let Ok(mut guard) = self.devices.write() {
            guard.insert(key.clone(), dto.clone());
        }
        self.persist_device(&key, &dto).await;
        self.publish_device_changed(principal, &dto).await;
        Ok(dto)
    }

    pub fn record_heartbeat(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        active_tasks: usize,
    ) {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        if let Ok(mut guard) = self.devices.write() {
            if let Some(dev) = guard.get_mut(&key) {
                dev.last_seen_at_ms = now_ms();
                dev.active_tasks = active_tasks;
                dev.status = if active_tasks > 0 {
                    DeviceStatus::Busy
                } else {
                    DeviceStatus::Online
                };
            }
        }
    }

    pub async fn disconnect_tunnel(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection_id: &str,
    ) {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let removed_live = if let Ok(mut guard) = self.tunnels.write() {
            if guard
                .get(&key)
                .is_some_and(|t| t.connection_id == connection_id)
            {
                guard.remove(&key)
            } else {
                None
            }
        } else {
            None
        };
        let Some(live) = removed_live else {
            return;
        };
        live.close_token.cancel();
        let updated = if let Ok(mut guard) = self.devices.write() {
            guard.get_mut(&key).map(|dev| {
                dev.status = DeviceStatus::Offline;
                dev.active_tasks = 0;
                dev.last_seen_at_ms = now_ms();
                dev.clone()
            })
        } else {
            None
        };
        if let Some(dto) = updated {
            self.persist_device(&key, &dto).await;
            self.publish_device_changed(principal, &dto).await;
        }
    }

    pub async fn forget_device(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
    ) -> RuntimeResult<bool> {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let evicted = self.tunnels.write().ok().and_then(|mut t| t.remove(&key));
        if let Some(live) = evicted {
            live.close_token.cancel();
        }
        let existed_mem = self
            .devices
            .write()
            .ok()
            .and_then(|mut g| g.remove(&key))
            .is_some();
        let existed_kv = self
            .host
            .storage_delete(&principal.tenant_id, &key.storage_key())
            .await
            .unwrap_or(false);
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
        Ok(existed_mem || existed_kv)
    }

    /// List all devices belonging strictly to `(principal.tenant_id, principal.user_id)`.
    pub async fn list_for_principal(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<UserDeviceDto>> {
        let mut by_id: BTreeMap<String, UserDeviceDto> = BTreeMap::new();
        // Load persisted records first (marked Offline unless live in memory).
        let prefix = DeviceKey::user_prefix(&principal.user_id);
        if let Ok(keys) = self.host.storage_list(&principal.tenant_id, &prefix).await {
            for k in keys {
                if let Ok(Some(val)) = self.host.storage_get(&principal.tenant_id, &k).await {
                    if let Ok(mut dto) = serde_json::from_value::<UserDeviceDto>(val) {
                        dto.status = DeviceStatus::Offline;
                        by_id.insert(dto.device_id.clone(), dto);
                    }
                }
            }
        }
        // Overlay live in-memory records.
        if let Ok(guard) = self.devices.read() {
            for (k, v) in guard.iter() {
                if k.tenant_id == principal.tenant_id && k.user_id == principal.user_id {
                    by_id.insert(v.device_id.clone(), v.clone());
                }
            }
        }
        Ok(by_id.into_values().collect())
    }

    pub fn has_tunnel(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        connection: Option<&str>,
    ) -> bool {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        self.tunnels.read().is_ok_and(|t| {
            t.get(&key).is_some_and(|live| {
                !live.tx.is_closed()
                    && !live.close_token.is_cancelled()
                    && connection.is_none_or(|c| c == live.connection_id)
            })
        })
    }

    pub fn send_to_device(
        &self,
        principal: &PrincipalContext,
        device_id: &str,
        frame: DeviceTunnelFrame,
    ) -> RuntimeResult<()> {
        let key = DeviceKey::new(&principal.tenant_id, &principal.user_id, device_id);
        let tx = self
            .tunnels
            .read()
            .map_err(|_| RuntimeError::Other("tunnel registry lock poisoned".into()))?
            .get(&key)
            .filter(|t| !t.close_token.is_cancelled() && !t.tx.is_closed())
            .map(|t| t.tx.clone())
            .ok_or_else(|| {
                RuntimeError::Other(format!(
                    "device '{device_id}' is offline or not owned by user '{}'",
                    principal.user_id
                ))
            })?;
        tx.try_send(frame).map_err(|e| {
            RuntimeError::Other(format!("failed to send frame to device '{device_id}': {e}"))
        })
    }

    pub async fn reap_stale(&self, ttl_secs: u64) -> usize {
        let cutoff = now_ms().saturating_sub(ttl_secs.saturating_mul(1000));
        let stale_keys: Vec<(DeviceKey, UserDeviceDto)> = self
            .devices
            .write()
            .ok()
            .map(|mut guard| {
                let mut changed = Vec::new();
                for (k, dev) in guard.iter_mut() {
                    if dev.status != DeviceStatus::Offline && dev.last_seen_at_ms < cutoff {
                        dev.status = DeviceStatus::Offline;
                        dev.active_tasks = 0;
                        changed.push((k.clone(), dev.clone()));
                    }
                }
                changed
            })
            .unwrap_or_default();

        let evicted_tunnels: Vec<LiveTunnel> = self
            .tunnels
            .write()
            .ok()
            .map(|mut tunnels| {
                stale_keys
                    .iter()
                    .filter_map(|(k, _)| tunnels.remove(k))
                    .collect()
            })
            .unwrap_or_default();
        for live in evicted_tunnels {
            live.close_token.cancel();
        }
        for (k, dto) in &stale_keys {
            self.persist_device(k, dto).await;
            let scoped_principal = PrincipalContext {
                tenant_id: k.tenant_id.clone(),
                user_id: k.user_id.clone(),
                email: String::new(),
                role: "member".to_string(),
                permissions: Default::default(),
                auth_method: "device_reaper".to_string(),
            };
            self.publish_device_changed(&scoped_principal, dto).await;
        }
        stale_keys.len()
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
                dev.last_seen_at_ms = ts_ms;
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
        self.tunnels
            .read()
            .ok()
            .and_then(|g| g.get(&key).map(|t| t.connection_id.clone()))
    }

    async fn persist_device(&self, key: &DeviceKey, dto: &UserDeviceDto) {
        if let Ok(val) = serde_json::to_value(dto) {
            let _ = self
                .host
                .storage_set(&key.tenant_id, &key.storage_key(), val)
                .await;
        }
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
