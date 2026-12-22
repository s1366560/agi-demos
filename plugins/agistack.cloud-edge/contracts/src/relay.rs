//! Host-side cross-replica device tunnel relay port for `agistack.cloud-edge`.

use agistack_plugin_sdk::native::RuntimeResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::DeviceTunnelFrame;

/// Frame relayed across Cloud replicas to reach whichever replica holds the
/// target device's live reverse WebSocket tunnel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayedTunnelFrame {
    pub origin_replica_id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub target_device_id: String,
    pub frame: DeviceTunnelFrame,
}

/// Host-injected cross-replica broker port enabling stateless multi-replica
/// Cloud-Edge device tunneling without binding the plugin to a specific transport.
#[async_trait]
pub trait DeviceTunnelRelayPort: Send + Sync {
    /// Stable identifier for the local Cloud replica (used to suppress self-echoes).
    fn replica_id(&self) -> &str;

    /// Publish a tunnel frame for a device whose live socket is held by a peer replica.
    async fn publish(
        &self,
        tenant_id: &str,
        user_id: &str,
        target_device_id: &str,
        frame: DeviceTunnelFrame,
    ) -> RuntimeResult<()>;

    /// Subscribe to relayed tunnel frames emitted by peer replicas.
    async fn subscribe(&self) -> RuntimeResult<mpsc::Receiver<RelayedTunnelFrame>>;
}
