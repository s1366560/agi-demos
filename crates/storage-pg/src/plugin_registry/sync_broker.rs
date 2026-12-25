//! Cross-replica PostgreSQL `LISTEN`/`NOTIFY` hint-only broker (`agistack_plugin_sync`).
//!
//! Security & reliability invariants (RFC 0001 Section 6.2):
//! - Payloads are strictly hint-only metadata (`<= 1024` bytes) and never carry config
//!   bodies, plugin archives, or secrets.
//! - `NOTIFY` is strictly a low-latency wake-up hint; replicas must always reconcile full
//!   authoritative state from PostgreSQL on reconnect and on periodic intervals.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use sqlx::PgPool;

use super::{validate_profile_name, validate_project_id};

/// Canonical PostgreSQL `LISTEN`/`NOTIFY` channel name for plugin sync hints.
pub const PLUGIN_SYNC_NOTIFY_CHANNEL: &str = "agistack_plugin_sync";

/// Strict hint-only payload ceiling (`1 KiB`, well below PostgreSQL's 8,000-byte limit).
pub const MAX_PLUGIN_SYNC_NOTIFY_BYTES: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSyncHintKind {
    DesiredRevision,
    TrustPublishers,
    NetworkPolicy,
    TaskUpdated,
}

/// Hint-only envelope broadcast across Cloud replicas via `NOTIFY agistack_plugin_sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSyncHintEnvelope {
    pub origin_replica_id: String,
    pub project_id: String,
    pub profile_name: String,
    pub desired_revision: i64,
    pub trust_generation: i64,
    pub kind: PluginSyncHintKind,
}

impl PluginSyncHintEnvelope {
    pub fn encode_bounded(&self) -> CoreResult<String> {
        if self.origin_replica_id.trim().is_empty() {
            return Err(CoreError::Plan(
                "plugin sync hint origin_replica_id must be non-empty".into(),
            ));
        }
        validate_project_id(&self.project_id)?;
        validate_profile_name(&self.profile_name)?;
        if self.desired_revision < 0 || self.trust_generation < 1 {
            return Err(CoreError::Plan(
                "plugin sync hint desired_revision must be >= 0 and trust_generation >= 1".into(),
            ));
        }
        let encoded = serde_json::to_string(self)
            .map_err(|e| CoreError::Storage(format!("serialize plugin sync hint: {e}")))?;
        if encoded.len() > MAX_PLUGIN_SYNC_NOTIFY_BYTES {
            return Err(CoreError::Plan(format!(
                "plugin sync NOTIFY payload ({} bytes) exceeds {} byte hint limit",
                encoded.len(),
                MAX_PLUGIN_SYNC_NOTIFY_BYTES
            )));
        }
        Ok(encoded)
    }

    pub fn decode(raw: &str) -> CoreResult<Self> {
        if raw.len() > MAX_PLUGIN_SYNC_NOTIFY_BYTES {
            return Err(CoreError::Plan(format!(
                "plugin sync NOTIFY payload ({} bytes) exceeds {} byte hint limit",
                raw.len(),
                MAX_PLUGIN_SYNC_NOTIFY_BYTES
            )));
        }
        let env: Self = serde_json::from_str(raw)
            .map_err(|e| CoreError::Storage(format!("decode plugin sync hint: {e}")))?;
        validate_project_id(&env.project_id)?;
        validate_profile_name(&env.profile_name)?;
        Ok(env)
    }
}

/// PostgreSQL `LISTEN`/`NOTIFY` hint broker for multi-replica plugin convergence.
#[derive(Clone)]
pub struct PgPluginSyncBroker {
    pool: PgPool,
    replica_id: String,
    channel: String,
}

impl PgPluginSyncBroker {
    pub fn new(pool: PgPool, replica_id: impl Into<String>) -> Self {
        Self {
            pool,
            replica_id: replica_id.into(),
            channel: PLUGIN_SYNC_NOTIFY_CHANNEL.to_string(),
        }
    }

    pub fn replica_id(&self) -> &str {
        &self.replica_id
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Broadcast a bounded hint-only sync notification to peer Cloud replicas.
    pub async fn notify(
        &self,
        project_id: &str,
        profile_name: &str,
        desired_revision: i64,
        trust_generation: i64,
        kind: PluginSyncHintKind,
    ) -> CoreResult<()> {
        let envelope = PluginSyncHintEnvelope {
            origin_replica_id: self.replica_id.clone(),
            project_id: project_id.to_string(),
            profile_name: profile_name.to_string(),
            desired_revision,
            trust_generation,
            kind,
        };
        let payload = envelope.encode_bounded()?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(&self.channel)
            .bind(&payload)
            .execute(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg NOTIFY plugin sync: {e}")))?;
        Ok(())
    }

    /// Open a dedicated `LISTEN` connection subscribed to `agistack_plugin_sync`.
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

    /// Returns `true` if `envelope` originated from a peer replica rather than self.
    pub fn is_from_peer(&self, envelope: &PluginSyncHintEnvelope) -> bool {
        envelope.origin_replica_id != self.replica_id
    }
}
