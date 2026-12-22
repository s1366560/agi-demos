//! `AgiStackRestore` (`agistack.io/v1alpha1`) custom resource definition and validation.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::cluster::AgiStackClusterSpec;
use super::{
    default_active_deadline_seconds, default_true, validate_disjoint_s3_prefixes, Condition,
    S3BackupDestination,
};

/// External backup source for disaster recovery into a brand-new cluster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExternalBackupSource {
    /// S3 location storing the backup archive and manifest.
    pub destination: S3BackupDestination,
    /// Object key pointing to the backup `manifest.json`.
    pub manifest_key: String,
}

impl ExternalBackupSource {
    /// Parent directory prefix of `manifest_key` (`None` for root-level object keys with no `/`).
    pub fn manifest_parent_prefix(&self) -> Option<&str> {
        let key = self.manifest_key.trim();
        key.rsplit_once('/')
            .map(|(parent, _)| parent)
            .filter(|p| !p.is_empty())
    }

    pub fn validate(&self) -> Result<(), String> {
        self.destination
            .validate("spec.externalSource.destination")?;
        let key = self.manifest_key.trim();
        if key.is_empty() {
            return Err("spec.externalSource.manifestKey must be non-empty".into());
        }
        if key.starts_with('/')
            || key.ends_with('/')
            || key
                .split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == ".")
        {
            return Err(
                "spec.externalSource.manifestKey must be a normalized relative object key".into(),
            );
        }
        if let Some(ref prefix) = self.destination.prefix {
            let norm_prefix = prefix.trim().trim_matches('/');
            let expected_prefix = format!("{norm_prefix}/");
            if !key.starts_with(&expected_prefix) {
                return Err(format!(
                    "spec.externalSource.manifestKey '{key}' must reside under destination.prefix '{norm_prefix}/'"
                ));
            }
        }
        Ok(())
    }
}

/// Desired state for a safe, mutually exclusive restore of an `AgiStackCluster`.
#[derive(CustomResource, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "agistack.io",
    version = "v1alpha1",
    kind = "AgiStackRestore",
    plural = "agistackrestores",
    singular = "agistackrestore",
    namespaced,
    shortname = "agir",
    status = "AgiStackRestoreStatus",
    doc = "Safe quiesced restore of an AgiStackCluster from an AgiStackBackup or external S3 manifest.",
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Cluster","type":"string","jsonPath":".spec.clusterRef"}"#,
    printcolumn = r#"{"name":"Backup","type":"string","jsonPath":".spec.backupRef"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackRestoreSpec {
    /// Name of the target `AgiStackCluster` in the same namespace.
    pub cluster_ref: String,
    /// Name of an existing `AgiStackBackup` CR in the same namespace (mutually exclusive with `externalSource`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
    /// External S3 backup location and manifest key (mutually exclusive with `backupRef`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_source: Option<ExternalBackupSource>,
    /// Restore S3 objects recorded in the backup manifest (default `true`).
    #[serde(default = "default_true")]
    pub restore_s3_artifacts: bool,
    /// Purge target S3 prefix before restoring (default `false`; strictly rejected unless `storage.s3.keyPrefix` is non-empty and disjoint from backup prefix).
    #[serde(default)]
    pub purge_s3_prefix_before_restore: bool,
    /// Allow restore even if `vaultKeyFingerprint` differs from the target cluster's vault master key (default `false`).
    #[serde(default)]
    pub ignore_vault_key_mismatch: bool,
    /// Quiesce HPA and scale Deployment to `0` before mutating PostgreSQL or S3 (default `true`).
    #[serde(default = "default_true")]
    pub suspend_cluster_during_restore: bool,
    /// Run `agistack-host migrate` after restoring PostgreSQL before resuming serving pods (default `true`).
    #[serde(default = "default_true")]
    pub run_post_restore_migration: bool,
    /// Optional override for the backup/restore runner image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_image: Option<String>,
    /// Maximum runtime in seconds for validation and restore Jobs (default `3600`).
    #[serde(default = "default_active_deadline_seconds")]
    pub active_deadline_seconds: i64,
}

impl AgiStackRestoreSpec {
    /// Validate self-contained invariants on the restore spec.
    pub fn validate(&self) -> Result<(), String> {
        if self.cluster_ref.trim().is_empty() {
            return Err("spec.clusterRef must be non-empty".into());
        }
        match (&self.backup_ref, &self.external_source) {
            (None, None) => {
                return Err(
                    "spec must specify exactly one of backupRef or externalSource (neither was set)"
                        .into(),
                );
            }
            (Some(_), Some(_)) => {
                return Err(
                    "spec must specify exactly one of backupRef or externalSource (both were set)"
                        .into(),
                );
            }
            (Some(backup_ref), None) => {
                if backup_ref.trim().is_empty() {
                    return Err("spec.backupRef must be non-empty when set".into());
                }
            }
            (None, Some(ext)) => {
                ext.validate()?;
            }
        }
        if self.purge_s3_prefix_before_restore && !self.restore_s3_artifacts {
            return Err(
                "spec.purgeS3PrefixBeforeRestore cannot be enabled when restoreS3Artifacts is false"
                    .into(),
            );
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

    /// Validate both self-contained restore invariants and cross-CRD S3 disjoint-prefix safety against the target cluster.
    pub fn validate_with_cluster(
        &self,
        cluster: &AgiStackClusterSpec,
        backup_destination: Option<&S3BackupDestination>,
    ) -> Result<(), String> {
        self.validate()?;
        if !self.purge_s3_prefix_before_restore {
            return Ok(());
        }
        let resolved_dest = self
            .external_source
            .as_ref()
            .map(|ext| &ext.destination)
            .or(backup_destination)
            .or_else(|| cluster.backup.as_ref().map(|b| &b.destination))
            .ok_or_else(|| {
                "cannot validate purgeS3PrefixBeforeRestore: unable to resolve backup S3 destination"
                    .to_string()
            })?;
        validate_disjoint_s3_prefixes(
            &cluster.storage.s3.bucket,
            cluster.storage.s3.key_prefix.as_deref(),
            &resolved_dest.bucket,
            resolved_dest.prefix.as_deref(),
            true,
        )?;
        if let Some(ref ext) = self.external_source {
            validate_disjoint_s3_prefixes(
                &cluster.storage.s3.bucket,
                cluster.storage.s3.key_prefix.as_deref(),
                &ext.destination.bucket,
                ext.manifest_parent_prefix(),
                true,
            )?;
        }
        Ok(())
    }
}

/// Lifecycle phase of an `AgiStackRestore`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RestorePhase {
    #[default]
    Pending,
    Validating,
    QuiescingCluster,
    Restoring,
    PostRestoreMigrate,
    ResumingCluster,
    Verifying,
    Succeeded,
    Failed,
}

/// Observed status of an `AgiStackRestore`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackRestoreStatus {
    #[serde(default)]
    pub phase: RestorePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_job_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_job_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_job_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
