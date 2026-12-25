//! Per-replica plugin sync telemetry (`plugin_replica_state`) and cluster-wide
//! convergence aggregation (`Synced` / `Syncing` / `PartiallyReady` / `Degraded` / `Unknown`)
//! aligned with RFC 0001 Sections 5.3, 6.3 & 6.4.

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{postgres::PgRow, Row};

use super::{ClusterSyncStatus, PgPluginRegistryStore, PluginSyncPhase};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginReplicaStateRecord {
    pub project_id: String,
    pub profile_name: String,
    pub replica_id: String,
    pub boot_id: String,
    pub host_version: String,
    pub applied_revision: i64,
    pub applied_trust_generation: i64,
    pub sync_phase: PluginSyncPhase,
    pub plugins_json: Value,
    pub last_error: Option<String>,
    pub last_sync_ms: i64,
    pub heartbeat_at_ms: i64,
    pub lease_expires_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct UpsertReplicaStateInput {
    pub replica_id: String,
    pub boot_id: String,
    pub host_version: String,
    pub applied_revision: i64,
    pub applied_trust_generation: i64,
    pub sync_phase: PluginSyncPhase,
    pub plugins_json: Value,
    pub last_error: Option<String>,
    pub last_sync_ms: i64,
    pub heartbeat_at_ms: i64,
    pub lease_expires_at_ms: i64,
}

/// Aggregated multi-replica convergence readout (RFC 0001 Section 6.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClusterSyncSummary {
    pub desired_revision: i64,
    /// Live non-expired replicas excluding `draining`.
    pub active_replicas: usize,
    /// Active replicas with `sync_phase == Synced` and `applied_revision >= desired_revision`.
    pub synced_replicas: usize,
    /// Active replicas still converging (`bootstrapping` / `syncing` or `applied_revision < desired_revision`).
    pub syncing_replicas: usize,
    /// Active replicas reporting `degraded`.
    pub degraded_replicas: usize,
    pub status: ClusterSyncStatus,
    pub replicas: Vec<PluginReplicaStateRecord>,
}

fn map_replica_row(row: &PgRow) -> CoreResult<PluginReplicaStateRecord> {
    let phase_raw: String = row.get("sync_phase");
    Ok(PluginReplicaStateRecord {
        project_id: row.get("project_id"),
        profile_name: row.get("profile_name"),
        replica_id: row.get("replica_id"),
        boot_id: row.get("boot_id"),
        host_version: row.get("host_version"),
        applied_revision: row.get("applied_revision"),
        applied_trust_generation: row.get("applied_trust_generation"),
        sync_phase: PluginSyncPhase::parse(&phase_raw)?,
        plugins_json: row.get("plugins_json"),
        last_error: row.get("last_error"),
        last_sync_ms: row.get("last_sync_ms"),
        heartbeat_at_ms: row.get("heartbeat_at_ms"),
        lease_expires_at_ms: row.get("lease_expires_at_ms"),
    })
}

/// Pure convergence classifier matching RFC 0001 Section 6.4 rules.
pub fn summarize_cluster_sync(
    desired_revision: i64,
    live_replicas: Vec<PluginReplicaStateRecord>,
) -> ClusterSyncSummary {
    let mut active_replicas = 0usize;
    let mut synced_replicas = 0usize;
    let mut syncing_replicas = 0usize;
    let mut degraded_replicas = 0usize;

    for rep in &live_replicas {
        if rep.sync_phase == PluginSyncPhase::Draining {
            continue;
        }
        active_replicas += 1;
        match rep.sync_phase {
            PluginSyncPhase::Degraded => degraded_replicas += 1,
            PluginSyncPhase::Synced if rep.applied_revision >= desired_revision => {
                synced_replicas += 1;
            }
            PluginSyncPhase::Synced | PluginSyncPhase::Syncing | PluginSyncPhase::Bootstrapping => {
                syncing_replicas += 1
            }
            PluginSyncPhase::Draining => {}
        }
    }

    let status = if active_replicas == 0 {
        ClusterSyncStatus::Unknown
    } else if degraded_replicas > 0 {
        ClusterSyncStatus::Degraded
    } else if synced_replicas == active_replicas {
        ClusterSyncStatus::Synced
    } else if synced_replicas > 0 {
        ClusterSyncStatus::PartiallyReady
    } else {
        ClusterSyncStatus::Syncing
    };

    ClusterSyncSummary {
        desired_revision,
        active_replicas,
        synced_replicas,
        syncing_replicas,
        degraded_replicas,
        status,
        replicas: live_replicas,
    }
}

impl PgPluginRegistryStore {
    /// Self-UPSERT this replica's observed plugin runtime state and heartbeat lease.
    pub async fn upsert_replica_state(
        &self,
        input: &UpsertReplicaStateInput,
    ) -> CoreResult<PluginReplicaStateRecord> {
        if input.replica_id.trim().is_empty()
            || input.boot_id.trim().is_empty()
            || input.host_version.trim().is_empty()
        {
            return Err(CoreError::Plan(
                "replica_id, boot_id, and host_version must be non-empty".into(),
            ));
        }
        if input.applied_revision < 0 || input.applied_trust_generation < 0 {
            return Err(CoreError::Plan(
                "applied_revision and applied_trust_generation must be >= 0".into(),
            ));
        }
        let row = sqlx::query(
            "INSERT INTO plugin_replica_state (
                project_id, profile_name, replica_id, boot_id, host_version,
                applied_revision, applied_trust_generation, sync_phase,
                plugins_json, last_error, last_sync_ms, heartbeat_at_ms, lease_expires_at_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (project_id, profile_name, replica_id) DO UPDATE SET
                boot_id = EXCLUDED.boot_id,
                host_version = EXCLUDED.host_version,
                applied_revision = EXCLUDED.applied_revision,
                applied_trust_generation = EXCLUDED.applied_trust_generation,
                sync_phase = EXCLUDED.sync_phase,
                plugins_json = EXCLUDED.plugins_json,
                last_error = EXCLUDED.last_error,
                last_sync_ms = EXCLUDED.last_sync_ms,
                heartbeat_at_ms = EXCLUDED.heartbeat_at_ms,
                lease_expires_at_ms = EXCLUDED.lease_expires_at_ms
             RETURNING *",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(input.replica_id.trim())
        .bind(input.boot_id.trim())
        .bind(input.host_version.trim())
        .bind(input.applied_revision)
        .bind(input.applied_trust_generation)
        .bind(input.sync_phase.as_str())
        .bind(&input.plugins_json)
        .bind(input.last_error.as_deref())
        .bind(input.last_sync_ms)
        .bind(input.heartbeat_at_ms)
        .bind(input.lease_expires_at_ms)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert plugin_replica_state: {e}")))?;
        map_replica_row(&row)
    }

    /// Mark a replica as `draining` (during SIGTERM pre-drain) so it leaves the active denominator.
    pub async fn mark_replica_draining(
        &self,
        replica_id: &str,
        boot_id: &str,
        now_ms: i64,
    ) -> CoreResult<bool> {
        let done = sqlx::query(
            "UPDATE plugin_replica_state
             SET sync_phase = 'draining',
                 heartbeat_at_ms = $5
             WHERE project_id = $1 AND profile_name = $2
               AND replica_id = $3 AND boot_id = $4",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(replica_id.trim())
        .bind(boot_id.trim())
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg mark replica draining: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    pub async fn list_live_replicas(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<PluginReplicaStateRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM plugin_replica_state
             WHERE project_id = $1 AND profile_name = $2
               AND lease_expires_at_ms >= $3
             ORDER BY replica_id ASC",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(now_ms)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list live plugin replicas: {e}")))?;
        rows.iter().map(map_replica_row).collect()
    }

    /// Aggregate live replica convergence against the authoritative `plugin_cluster_head.desired_revision`.
    pub async fn aggregate_cluster_sync(&self, now_ms: i64) -> CoreResult<ClusterSyncSummary> {
        let desired_revision = self
            .get_head()
            .await?
            .map(|h| h.desired_revision)
            .unwrap_or(0);
        let live = self.list_live_replicas(now_ms).await?;
        Ok(summarize_cluster_sync(desired_revision, live))
    }

    pub async fn prune_expired_replicas(&self, now_ms: i64) -> CoreResult<u64> {
        let done = sqlx::query(
            "DELETE FROM plugin_replica_state
             WHERE project_id = $1 AND profile_name = $2
               AND lease_expires_at_ms < $3",
        )
        .bind(&self.project_id)
        .bind(&self.profile_name)
        .bind(now_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg prune expired plugin replicas: {e}")))?;
        Ok(done.rows_affected())
    }
}
