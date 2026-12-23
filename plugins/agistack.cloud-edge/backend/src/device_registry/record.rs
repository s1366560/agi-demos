//! Persisted device presence envelope and local delivery outcome types.

use agistack_cloud_edge_contracts::{DeviceStatus, DeviceTunnelFrame, UserDeviceDto};

pub(super) enum LocalSend {
    Delivered,
    Full,
    Closed(DeviceTunnelFrame),
    Missing(DeviceTunnelFrame),
}

/// Internal storage envelope for `devices/{user_id}/{device_id}`. Flattens `UserDeviceDto`
/// so existing wire DTOs and legacy records remain unchanged while tracking multi-replica
/// ownership (`owner_replica_id`, `owner_connection_id`) when a tunnel relay is attached.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PersistedDeviceRecord {
    #[serde(flatten)]
    pub(super) dto: UserDeviceDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) owner_replica_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) owner_connection_id: Option<String>,
}

impl PersistedDeviceRecord {
    pub(super) fn is_online(&self) -> bool {
        matches!(self.dto.status, DeviceStatus::Online | DeviceStatus::Busy)
    }

    pub(super) fn is_owned_by(
        &self,
        local_replica_id: &str,
        removed_connection_id: Option<&str>,
    ) -> bool {
        let replica_matches = self
            .owner_replica_id
            .as_deref()
            .is_none_or(|owner| owner == local_replica_id);
        let conn_matches = match (&self.owner_connection_id, removed_connection_id) {
            (Some(persisted), Some(removed)) => persisted == removed,
            (Some(_), None) => false,
            (None, _) => true,
        };
        replica_matches && conn_matches
    }

    pub(super) fn matches_local_connection(
        &self,
        local_replica_id: &str,
        local_connection_id: Option<&str>,
    ) -> bool {
        self.owner_replica_id.as_deref() == Some(local_replica_id)
            && self.owner_connection_id.as_deref() == local_connection_id
    }
}
