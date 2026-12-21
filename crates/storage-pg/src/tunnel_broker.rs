//! Cross-replica PostgreSQL `LISTEN`/`NOTIFY` broker for routing `DeviceTunnelFrame`
//! commands (dispatch, cancel, steer, approval) to whichever Cloud replica holds the
//! target device's live reverse WebSocket tunnel.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::postgres::PgListener;
use sqlx::PgPool;

/// Canonical PostgreSQL `LISTEN`/`NOTIFY` channel name for device tunnel cross-replica relay.
pub const DEVICE_TUNNEL_NOTIFY_CHANNEL: &str = "agistack_device_tunnel";

/// Safe payload ceiling staying below PostgreSQL's hard 8000-byte `NOTIFY` limit.
pub const MAX_PG_NOTIFY_PAYLOAD_BYTES: usize = 7_500;

/// Serializable envelope relayed across Cloud replicas via `NOTIFY agistack_device_tunnel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelBrokerEnvelope {
    pub origin_replica_id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub target_device_id: String,
    pub frame: Value,
}

impl TunnelBrokerEnvelope {
    pub fn encode_bounded(&self) -> CoreResult<String> {
        let encoded = serde_json::to_string(self)
            .map_err(|e| CoreError::Storage(format!("serialize tunnel broker envelope: {e}")))?;
        if encoded.len() > MAX_PG_NOTIFY_PAYLOAD_BYTES {
            return Err(CoreError::Plan(format!(
                "tunnel broker NOTIFY payload ({} bytes) exceeds {} byte limit",
                encoded.len(),
                MAX_PG_NOTIFY_PAYLOAD_BYTES
            )));
        }
        Ok(encoded)
    }

    pub fn decode(raw: &str) -> CoreResult<Self> {
        serde_json::from_str(raw)
            .map_err(|e| CoreError::Storage(format!("decode tunnel broker envelope: {e}")))
    }
}

/// PostgreSQL `LISTEN`/`NOTIFY` broker enabling multi-replica `agistack.cloud-edge` tunnels.
#[derive(Clone)]
pub struct PgDeviceTunnelBroker {
    pool: PgPool,
    replica_id: String,
    channel: String,
}

impl PgDeviceTunnelBroker {
    pub fn new(pool: PgPool, replica_id: impl Into<String>) -> Self {
        Self {
            pool,
            replica_id: replica_id.into(),
            channel: DEVICE_TUNNEL_NOTIFY_CHANNEL.to_string(),
        }
    }

    pub fn replica_id(&self) -> &str {
        &self.replica_id
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Publish a tunnel frame to peer Cloud replicas using PostgreSQL `NOTIFY`.
    pub async fn notify_device(
        &self,
        tenant_id: &str,
        user_id: &str,
        target_device_id: &str,
        frame: Value,
    ) -> CoreResult<()> {
        let envelope = TunnelBrokerEnvelope {
            origin_replica_id: self.replica_id.clone(),
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            target_device_id: target_device_id.to_string(),
            frame,
        };
        let payload = envelope.encode_bounded()?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(&self.channel)
            .bind(&payload)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg NOTIFY device tunnel: {e}")))?;
        Ok(())
    }

    /// Open a dedicated PostgreSQL `LISTEN` connection subscribed to the device tunnel channel.
    pub async fn subscribe(&self) -> CoreResult<PgListener> {
        let mut listener = PgListener::connect_with(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg LISTEN connect: {e}")))?;
        listener
            .listen(&self.channel)
            .await
            .map_err(|e| CoreError::Storage(format!("pg LISTEN {}: {e}", self.channel)))?;
        Ok(listener)
    }

    /// Returns `true` if `envelope` originated from another Cloud replica and should be processed locally.
    pub fn is_from_peer(&self, envelope: &TunnelBrokerEnvelope) -> bool {
        envelope.origin_replica_id != self.replica_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tunnel_broker_envelope_roundtrips_and_enforces_notify_limit() {
        let env = TunnelBrokerEnvelope {
            origin_replica_id: "replica-a".into(),
            tenant_id: "t1".into(),
            user_id: "u1".into(),
            target_device_id: "dev-1".into(),
            frame: json!({ "type": "task_cancel", "task_id": "ctask-1" }),
        };
        let encoded = env.encode_bounded().expect("encode bounded");
        let decoded = TunnelBrokerEnvelope::decode(&encoded).expect("decode");
        assert_eq!(decoded, env);

        let oversized = TunnelBrokerEnvelope {
            frame: json!({ "blob": "x".repeat(MAX_PG_NOTIFY_PAYLOAD_BYTES + 128) }),
            ..env
        };
        assert!(oversized.encode_bounded().is_err());
    }
}
