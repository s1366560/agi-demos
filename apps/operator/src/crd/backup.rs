//! `AgiStackBackup` (`agistack.io/v1alpha1`) custom resource definition and validation.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{default_active_deadline_seconds, default_true, Condition, S3BackupDestination};

/// Desired state for a consistent PostgreSQL + S3 backup of an `AgiStackCluster`.
#[derive(CustomResource, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "agistack.io",
    version = "v1alpha1",
    kind = "AgiStackBackup",
    plural = "agistackbackups",
    singular = "agistackbackup",
    namespaced,
    shortname = "agib",
    status = "AgiStackBackupStatus",
    doc = "On-demand or scheduled backup of an AgiStackCluster (PostgreSQL and S3 artifacts).",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Cluster","type":"string","jsonPath":".spec.clusterRef"}"#,
    printcolumn = r#"{"name":"Bytes","type":"integer","jsonPath":".status.postgresDumpBytes"}"#,
    printcolumn = r#"{"name":"S3Objects","type":"integer","jsonPath":".status.s3ObjectCount"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackBackupSpec {
    /// Name of the target `AgiStackCluster` in the same namespace.
    pub cluster_ref: String,
    /// Optional backup destination override (defaults to the cluster's `spec.backup.destination`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<S3BackupDestination>,
    /// Optional override for the backup runner image containing `agistack-operator` and `postgresql-client`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_image: Option<String>,
    /// Whether to copy source S3 objects alongside the PostgreSQL dump (default `true`).
    #[serde(default = "default_true")]
    pub include_s3_artifacts: bool,
    /// Delete remote S3 backup objects via finalizer when this CR is deleted (default `false`; `true` for retention-managed scheduled backups).
    #[serde(default)]
    pub delete_remote_on_delete: bool,
    /// Maximum runtime in seconds for the backup Kubernetes Job (default `3600`).
    #[serde(default = "default_active_deadline_seconds")]
    pub active_deadline_seconds: i64,
}

impl AgiStackBackupSpec {
    /// Validate backup spec fields before scheduling a backup Job.
    pub fn validate(&self) -> Result<(), String> {
        if self.cluster_ref.trim().is_empty() {
            return Err("spec.clusterRef must be non-empty".into());
        }
        if let Some(ref dest) = self.destination {
            dest.validate("spec.destination")?;
        }
        if let Some(ref img) = self.tools_image {
            if img.trim().is_empty() {
                return Err("spec.toolsImage must be non-empty when set".into());
            }
        }
        if self.active_deadline_seconds < 1 {
            return Err("spec.activeDeadlineSeconds must be >= 1".into());
        }
        Ok(())
    }
}

/// Execution phase of an `AgiStackBackup`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum BackupPhase {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
}

/// Observed status of an `AgiStackBackup`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackBackupStatus {
    #[serde(default)]
    pub phase: BackupPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_dump_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_dump_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_object_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
