//! Kubernetes Operator infrastructure status, freshness, double-confirmation, and CR request DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Explicit observability freshness state distinguishing Fresh, Stale, and Unknown telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum FreshnessState {
    Fresh,
    Stale,
    Unknown,
}

/// Normalized Kubernetes condition surfaced on Operator CRs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ClusterConditionDto {
    pub condition_type: String,
    pub status: String,
    pub reason: String,
    pub message: String,
    #[ts(type = "number | null")]
    pub observed_generation: Option<i64>,
    pub last_transition_time: String,
}

/// Read-only Kubernetes Pod status summary (never exposes container env secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct PodSummaryDto {
    pub name: String,
    pub namespace: String,
    pub phase: String,
    pub ready: bool,
    #[ts(type = "number")]
    pub restart_count: u32,
    pub node_name: Option<String>,
    pub image: Option<String>,
    pub started_at: Option<String>,
}

/// Health and leader-election snapshot for `agistack-operator`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct OperatorStatusDto {
    pub freshness: FreshnessState,
    pub reachable: bool,
    pub ready: bool,
    pub is_leader: bool,
    pub watch_namespace: Option<String>,
    pub version: Option<String>,
    #[ts(type = "number | null")]
    pub reconciles_total: Option<u64>,
    #[ts(type = "number | null")]
    pub reconcile_errors_total: Option<u64>,
    #[ts(type = "number | null")]
    pub uptime_seconds: Option<u64>,
    #[ts(type = "number")]
    pub observed_at_ms: i64,
    pub error_detail: Option<String>,
}

/// Read-only summary of an `AgiStackBackup` CR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct BackupSummaryDto {
    pub name: String,
    pub namespace: String,
    pub cluster_ref: String,
    pub phase: String,
    pub job_name: Option<String>,
    pub manifest_key: Option<String>,
    #[ts(type = "number | null")]
    pub postgres_dump_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub s3_object_count: Option<u64>,
    pub cluster_image: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub message: Option<String>,
}

/// Read-only summary of an `AgiStackRestore` CR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct RestoreSummaryDto {
    pub name: String,
    pub namespace: String,
    pub cluster_ref: String,
    pub backup_ref: Option<String>,
    pub phase: String,
    pub validation_job_name: Option<String>,
    pub restore_job_name: Option<String>,
    pub migration_job_name: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub message: Option<String>,
}

/// Overview row for an `AgiStackCluster` separating desired spec vs actual status vs staleness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ClusterOverviewDto {
    pub namespace: String,
    pub name: String,
    pub freshness: FreshnessState,
    pub phase: String,
    pub upgrade_phase: String,
    #[ts(type = "number")]
    pub generation: i64,
    #[ts(type = "number | null")]
    pub observed_generation: Option<i64>,
    pub desired_image: String,
    pub actual_image: Option<String>,
    pub desired_replicas: i32,
    pub ready_replicas: i32,
    pub autoscaling_enabled: bool,
    pub min_replicas: Option<i32>,
    pub max_replicas: Option<i32>,
    pub maintenance_paused: bool,
    pub maintenance_owner: Option<String>,
    pub sandbox_mode: String,
    pub backup_schedule: Option<String>,
    pub last_scheduled_backup_time: Option<String>,
    #[ts(type = "number")]
    pub bound_tenant_count: u64,
    pub conditions: Vec<ClusterConditionDto>,
    #[ts(type = "number")]
    pub observed_at_ms: i64,
    pub stale_reason: Option<String>,
}

/// Detailed view of a single `AgiStackCluster` including pods, backups, restores, and bound tenants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ClusterDetailDto {
    pub overview: ClusterOverviewDto,
    pub pods: Vec<PodSummaryDto>,
    pub backups: Vec<BackupSummaryDto>,
    pub restores: Vec<RestoreSummaryDto>,
    pub bound_tenant_ids: Vec<String>,
    pub host_metrics_freshness: FreshnessState,
    #[ts(type = "number | null")]
    pub active_ws_connections: Option<u64>,
    #[ts(type = "number | null")]
    pub active_sse_connections: Option<u64>,
    #[ts(type = "number | null")]
    pub active_plugins: Option<u64>,
    pub host_metrics_error: Option<String>,
}

/// Request to mint a short-lived HMAC-signed double-confirmation challenge for a high-risk action.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ConfirmChallengeRequest {
    pub action: String,
    pub target_ref: String,
    #[ts(type = "Record<string, unknown>")]
    pub payload: serde_json::Value,
}

/// Server-signed impact preview and confirmation challenge returned before executing a high-risk op.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ConfirmChallengeDto {
    pub confirm_token: String,
    pub required_phrase: String,
    pub action: String,
    pub target_ref: String,
    pub impact_summary: String,
    pub affected_tenants: Vec<String>,
    pub rollback_guidance: String,
    #[ts(type = "number")]
    pub expires_at_ms: i64,
}

/// Double-confirmation proof attached to high-risk mutations.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ConfirmSubmissionDto {
    pub confirm_token: String,
    pub confirm_phrase: String,
    pub idempotency_key: String,
}

/// Constrained declarative request to create an ad-hoc `AgiStackBackup` CR.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TriggerBackupRequest {
    pub name: Option<String>,
    #[serde(default = "default_true_dto")]
    pub include_s3_artifacts: bool,
    #[serde(default)]
    pub delete_remote_on_delete: bool,
    pub idempotency_key: String,
}

/// Constrained declarative request to create an `AgiStackRestore` CR (requires double-confirmation).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TriggerRestoreRequest {
    pub name: Option<String>,
    pub backup_ref: String,
    #[serde(default = "default_true_dto")]
    pub restore_s3_artifacts: bool,
    #[serde(default = "default_true_dto")]
    pub suspend_cluster_during_restore: bool,
    #[serde(default = "default_true_dto")]
    pub run_post_restore_migration: bool,
    pub confirm: ConfirmSubmissionDto,
}

/// Constrained allowlisted patch against `AgiStackCluster.spec` (replicas, HPA, image).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct PatchClusterSpecRequest {
    #[serde(default)]
    pub replicas: Option<i32>,
    #[serde(default)]
    pub autoscaling_enabled: Option<bool>,
    #[serde(default)]
    pub min_replicas: Option<i32>,
    #[serde(default)]
    pub max_replicas: Option<i32>,
    #[serde(default)]
    pub image_tag: Option<String>,
    #[serde(default)]
    pub image_digest: Option<String>,
    pub confirm: Option<ConfirmSubmissionDto>,
    pub idempotency_key: String,
}

/// Constrained patch against `AgiStackCluster.spec.maintenance` (`paused` / `forceResumeToken`).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ClusterMaintenanceRequest {
    pub paused: bool,
    #[serde(default)]
    pub force_resume_token: Option<String>,
    pub confirm: ConfirmSubmissionDto,
}

/// Structured receipt returned after submitting a declarative CR request through the Operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct DeclarativeActionReceiptDto {
    pub request_id: String,
    pub action: String,
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub status: String,
    pub rollback_hint: String,
    #[ts(type = "number")]
    pub accepted_at_ms: i64,
}

fn default_true_dto() -> bool {
    true
}
