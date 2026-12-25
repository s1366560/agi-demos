//! RFC 0001 Phase 1B: PostgreSQL authoritative plugin registry, immutable artifact
//! generation fencing, cluster FIFO task queue, replica convergence telemetry,
//! backup/GC pin barriers, and `LISTEN`/`NOTIFY` hint-only sync broker.

pub mod artifacts;
pub mod desired;
pub mod pins;
pub mod pins_gc;
pub mod replicas;
pub mod sync_broker;
pub mod tasks;

#[cfg(test)]
mod admission_concurrency_tests;
#[cfg(test)]
mod gc_ui_lease_tests;
#[cfg(test)]
mod tests;

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

pub use artifacts::{PluginArtifactRecord, ReserveArtifactInput, ReserveArtifactOutcome};
pub use desired::{
    CommitDesiredOutcome, DesiredStateMutation, PluginClusterHeadRecord,
    PluginCompatExemptionRecord, PluginDesiredPackageRecord, PluginDesiredRowRecord,
    PluginDesiredSnapshot, PluginMarketIndexRecord, PluginTrustedPublisherRecord,
};
pub use pins_gc::{
    AcquirePinInput, BackupBarrierStatus, PluginArtifactPinRecord, PluginS3GcQueueEntry,
    RestoreCleanupSummary, StageGcOptions,
};
pub use replicas::{ClusterSyncSummary, PluginReplicaStateRecord, UpsertReplicaStateInput};
pub use sync_broker::{
    PgPluginSyncBroker, PluginSyncHintEnvelope, PluginSyncHintKind, MAX_PLUGIN_SYNC_NOTIFY_BYTES,
    PLUGIN_SYNC_NOTIFY_CHANNEL,
};
pub use tasks::{
    EnqueuePluginTaskInput, EnqueueTaskOutcome, FinishPluginTaskInput, NewPluginHubLog,
    PluginHubLogRecord, PluginTaskRecord,
};

/// Top-level S3 sub-namespace aligned 1:1 with `agistack-storage-s3::PLUGIN_ARTIFACT_NAMESPACE`.
pub const PLUGIN_ARTIFACT_NAMESPACE: &str = "plugins/v1";
/// Maximum signed `.agipkg` archive size (`64 MiB`), matching `agipkg::codec` & Phase 1A S3 store.
pub const MAX_PLUGIN_ARCHIVE_BYTES: i64 = 64 * 1024 * 1024;
/// Maximum persisted log lines per `plugin_tasks` row (RFC 0001 Section 5.3).
pub const MAX_TASK_LOG_LINES: usize = 120;
/// Maximum retained `plugin_hub_logs` entries per `(project_id, profile_name)` (RFC 0001 Section 5.3).
pub const MAX_HUB_LOG_ROWS: i64 = 2_000;
/// Minimum migration version required for the Cloud plugin registry (`0016_cloud_plugin_registry.sql`).
pub const MIN_PLUGIN_REGISTRY_MIGRATION_VERSION: i64 = 16;

const MAX_SCOPE_ID_LEN: usize = 128;
const MAX_KEY_PREFIX_LEN: usize = 256;
const MAX_KEY_PREFIX_SEGMENTS: usize = 8;
const PLUGIN_ARTIFACT_SUFFIX: &str = ".agipkg";

/// Validate a canonical scope identifier (`project_id`, key-prefix segment):
/// `1..=128` ASCII `[A-Za-z0-9_-]`, matching `agistack-storage-s3::validate_id` 1:1.
pub fn validate_project_id(project_id: &str) -> CoreResult<()> {
    if project_id.is_empty()
        || project_id.len() > MAX_SCOPE_ID_LEN
        || !project_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::Plan(format!(
            "invalid plugin registry project_id '{project_id}'"
        )));
    }
    Ok(())
}

/// Validate a canonical non-empty profile name (`1..=64` ASCII `[A-Za-z0-9_.-]`).
pub fn validate_profile_name(profile_name: &str) -> CoreResult<()> {
    if profile_name.is_empty()
        || profile_name.len() > 64
        || !profile_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(CoreError::Plan(format!(
            "invalid plugin registry profile_name '{profile_name}'"
        )));
    }
    Ok(())
}

/// Validate a canonical 64-character lowercase hexadecimal SHA-256 digest.
pub fn validate_archive_sha256(digest: &str) -> CoreResult<()> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CoreError::Plan(
            "invalid plugin archive sha256: expected 64 lowercase hex characters".into(),
        ));
    }
    Ok(())
}

/// Validate a positive monotonic storage generation (`>= 1`).
pub fn validate_storage_generation(storage_generation: i64) -> CoreResult<()> {
    if storage_generation < 1 {
        return Err(CoreError::Plan(
            "invalid plugin artifact storage_generation: must be >= 1".into(),
        ));
    }
    Ok(())
}

/// Validate an optional S3 key prefix (`1..=256` bytes, no leading/trailing `/`,
/// at most 8 segments each matching `validate_project_id`), matching Phase 1A 1:1.
pub fn validate_s3_key_prefix(prefix: &str) -> CoreResult<&str> {
    if prefix.is_empty()
        || prefix.len() > MAX_KEY_PREFIX_LEN
        || prefix.starts_with('/')
        || prefix.ends_with('/')
    {
        return Err(CoreError::Plan(
            "invalid S3 key prefix: must be non-empty, <= 256 bytes, without leading/trailing '/'"
                .into(),
        ));
    }
    let segments: Vec<&str> = prefix.split('/').collect();
    if segments.len() > MAX_KEY_PREFIX_SEGMENTS {
        return Err(CoreError::Plan(
            "invalid S3 key prefix: too many path segments".into(),
        ));
    }
    for seg in segments {
        validate_project_id(seg)
            .map_err(|_| CoreError::Plan(format!("invalid S3 key prefix segment '{seg}'")))?;
    }
    Ok(prefix)
}

/// Resolve the canonical S3 object key aligned 1:1 with
/// `agistack-storage-s3::S3PluginArtifactStore::object_key`:
/// `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`.
pub fn canonical_plugin_artifact_s3_key(
    key_prefix: Option<&str>,
    project_id: &str,
    archive_sha256: &str,
    storage_generation: i64,
) -> CoreResult<String> {
    validate_project_id(project_id)?;
    validate_archive_sha256(archive_sha256)?;
    validate_storage_generation(storage_generation)?;
    match key_prefix {
        Some(raw) => {
            let clean = validate_s3_key_prefix(raw)?;
            Ok(format!(
                "{clean}/{PLUGIN_ARTIFACT_NAMESPACE}/projects/{project_id}/artifacts/{archive_sha256}.g{storage_generation}{PLUGIN_ARTIFACT_SUFFIX}"
            ))
        }
        None => Ok(format!(
            "{PLUGIN_ARTIFACT_NAMESPACE}/projects/{project_id}/artifacts/{archive_sha256}.g{storage_generation}{PLUGIN_ARTIFACT_SUFFIX}"
        )),
    }
}

/// Four-state artifact GC tombstone lifecycle (RFC 0001 v1.1 Section 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginArtifactGcState {
    Staging,
    Active,
    Deleting,
    Deleted,
}

impl PluginArtifactGcState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staging => "staging",
            Self::Active => "active",
            Self::Deleting => "deleting",
            Self::Deleted => "deleted",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "staging" => Ok(Self::Staging),
            "active" => Ok(Self::Active),
            "deleting" => Ok(Self::Deleting),
            "deleted" => Ok(Self::Deleted),
            other => Err(CoreError::Storage(format!(
                "unknown plugin artifact gc_state '{other}'"
            ))),
        }
    }
}

/// Cluster first-boot default plugin bootstrap status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginBootstrapStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

impl PluginBootstrapStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(CoreError::Storage(format!(
                "unknown plugin bootstrap_status '{other}'"
            ))),
        }
    }
}

/// Source kind for a logical `plugin_desired_rows` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRowSource {
    Installed,
    Native,
}

impl PluginRowSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::Native => "native",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "installed" => Ok(Self::Installed),
            "native" => Ok(Self::Native),
            other => Err(CoreError::Storage(format!(
                "unknown plugin desired row source '{other}'"
            ))),
        }
    }
}

/// Cluster plugin task operation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTaskOperation {
    Install,
    Update,
    Rollback,
    Uninstall,
    Bootstrap,
}

impl PluginTaskOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Rollback => "rollback",
            Self::Uninstall => "uninstall",
            Self::Bootstrap => "bootstrap",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "install" => Ok(Self::Install),
            "update" => Ok(Self::Update),
            "rollback" => Ok(Self::Rollback),
            "uninstall" => Ok(Self::Uninstall),
            "bootstrap" => Ok(Self::Bootstrap),
            other => Err(CoreError::Storage(format!(
                "unknown plugin task operation '{other}'"
            ))),
        }
    }
}

/// Cluster plugin task lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTaskStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl PluginTaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(CoreError::Storage(format!(
                "unknown plugin task status '{other}'"
            ))),
        }
    }
}

/// Per-replica plugin sync phase reported in `plugin_replica_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSyncPhase {
    Bootstrapping,
    Synced,
    Syncing,
    Degraded,
    Draining,
}

impl PluginSyncPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bootstrapping => "bootstrapping",
            Self::Synced => "synced",
            Self::Syncing => "syncing",
            Self::Degraded => "degraded",
            Self::Draining => "draining",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "bootstrapping" => Ok(Self::Bootstrapping),
            "synced" => Ok(Self::Synced),
            "syncing" => Ok(Self::Syncing),
            "degraded" => Ok(Self::Degraded),
            "draining" => Ok(Self::Draining),
            other => Err(CoreError::Storage(format!(
                "unknown plugin sync_phase '{other}'"
            ))),
        }
    }
}

/// Aggregated multi-replica convergence status (RFC 0001 Section 6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterSyncStatus {
    Synced,
    Syncing,
    PartiallyReady,
    Degraded,
    Unknown,
}

/// Pin kind for `plugin_artifact_pins`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginPinKind {
    BackupSnapshot,
    RollbackHold,
    PolicyHold,
}

impl PluginPinKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BackupSnapshot => "backup_snapshot",
            Self::RollbackHold => "rollback_hold",
            Self::PolicyHold => "policy_hold",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw {
            "backup_snapshot" => Ok(Self::BackupSnapshot),
            "rollback_hold" => Ok(Self::RollbackHold),
            "policy_hold" => Ok(Self::PolicyHold),
            other => Err(CoreError::Storage(format!(
                "unknown plugin pin_kind '{other}'"
            ))),
        }
    }
}

/// PostgreSQL authoritative plugin registry store scoped to a validated `(project_id, profile_name)`.
#[derive(Clone)]
pub struct PgPluginRegistryStore {
    pub(crate) pool: PgPool,
    pub(crate) project_id: String,
    pub(crate) profile_name: String,
    pub(crate) s3_key_prefix: Option<String>,
}

impl PgPluginRegistryStore {
    pub fn new(
        pool: PgPool,
        project_id: &str,
        profile_name: &str,
        s3_key_prefix: Option<&str>,
    ) -> CoreResult<Self> {
        validate_project_id(project_id)?;
        validate_profile_name(profile_name)?;
        let validated_prefix = match s3_key_prefix {
            Some(p) => Some(validate_s3_key_prefix(p)?.to_string()),
            None => None,
        };
        Ok(Self {
            pool,
            project_id: project_id.to_string(),
            profile_name: profile_name.to_string(),
            s3_key_prefix: validated_prefix,
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    pub fn s3_key_prefix(&self) -> Option<&str> {
        self.s3_key_prefix.as_deref()
    }

    pub fn object_key(&self, archive_sha256: &str, storage_generation: i64) -> CoreResult<String> {
        canonical_plugin_artifact_s3_key(
            self.s3_key_prefix.as_deref(),
            &self.project_id,
            archive_sha256,
            storage_generation,
        )
    }
}

pub(crate) fn is_pg_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == "23505")
}

pub(crate) fn is_pg_foreign_key_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| code == "23503")
}
