//! Day-2 operations, scaling, networking, monitoring, pod overrides, and status
//! types for `AgiStackCluster` (`agistack.io/v1alpha1`).

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    Affinity, ResourceRequirements, Toleration, TopologySpreadConstraint,
};
use k8s_openapi::api::networking::v1::{IngressTLS, NetworkPolicyEgressRule};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{default_true, parse_k8s_cron, Condition, S3BackupDestination};

fn default_min_replicas() -> i32 {
    2
}

fn default_max_replicas() -> i32 {
    10
}

fn default_target_cpu_utilization() -> Option<i32> {
    Some(70)
}

fn default_target_memory_utilization() -> Option<i32> {
    Some(80)
}

fn default_scale_down_stabilization_seconds() -> i32 {
    300
}

fn default_progress_deadline_seconds() -> i32 {
    600
}

fn default_migration_backoff_limit() -> i32 {
    2
}

fn default_max_backups() -> i32 {
    7
}

fn default_metrics_port() -> i32 {
    9090
}

fn default_termination_grace_period_seconds() -> i64 {
    45
}

fn default_pre_drain_seconds() -> i64 {
    5
}

/// HorizontalPodAutoscaler settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutoscalingSpec {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_min_replicas")]
    pub min_replicas: i32,
    #[serde(default = "default_max_replicas")]
    pub max_replicas: i32,
    #[serde(
        default = "default_target_cpu_utilization",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_cpu_utilization_percentage: Option<i32>,
    #[serde(
        default = "default_target_memory_utilization",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_memory_utilization_percentage: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_active_ws_per_pod: Option<i32>,
    #[serde(default = "default_scale_down_stabilization_seconds")]
    pub scale_down_stabilization_seconds: i32,
}

impl Default for AutoscalingSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            min_replicas: default_min_replicas(),
            max_replicas: default_max_replicas(),
            target_cpu_utilization_percentage: default_target_cpu_utilization(),
            target_memory_utilization_percentage: default_target_memory_utilization(),
            target_active_ws_per_pod: None,
            scale_down_stabilization_seconds: default_scale_down_stabilization_seconds(),
        }
    }
}

impl AutoscalingSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.min_replicas < 1 {
            return Err("spec.autoscaling.minReplicas must be >= 1".into());
        }
        if self.max_replicas < self.min_replicas {
            return Err("spec.autoscaling.maxReplicas must be >= minReplicas".into());
        }
        if let Some(cpu) = self.target_cpu_utilization_percentage {
            if !(1..=100).contains(&cpu) {
                return Err(
                    "spec.autoscaling.targetCpuUtilizationPercentage must be in 1..=100".into(),
                );
            }
        }
        if let Some(mem) = self.target_memory_utilization_percentage {
            if !(1..=100).contains(&mem) {
                return Err(
                    "spec.autoscaling.targetMemoryUtilizationPercentage must be in 1..=100".into(),
                );
            }
        }
        if let Some(ws) = self.target_active_ws_per_pod {
            if ws < 1 {
                return Err("spec.autoscaling.targetActiveWsPerPod must be >= 1".into());
            }
        }
        if self.scale_down_stabilization_seconds < 0 {
            return Err("spec.autoscaling.scaleDownStabilizationSeconds must be >= 0".into());
        }
        Ok(())
    }
}

/// Controlled upgrade orchestration settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeSpec {
    #[serde(default)]
    pub backup_before_upgrade: bool,
    #[serde(default = "default_true")]
    pub run_migration_job: bool,
    #[serde(default = "default_progress_deadline_seconds")]
    pub progress_deadline_seconds: i32,
    #[serde(default = "default_migration_backoff_limit")]
    pub migration_backoff_limit: i32,
    #[serde(default)]
    pub auto_rollback_on_rollout_failure: bool,
}

impl Default for UpgradeSpec {
    fn default() -> Self {
        Self {
            backup_before_upgrade: false,
            run_migration_job: true,
            progress_deadline_seconds: default_progress_deadline_seconds(),
            migration_backoff_limit: default_migration_backoff_limit(),
            auto_rollback_on_rollout_failure: false,
        }
    }
}

impl UpgradeSpec {
    pub fn validate(&self, has_backup_config: bool) -> Result<(), String> {
        if self.backup_before_upgrade && !has_backup_config {
            return Err(
                "spec.upgrade.backupBeforeUpgrade requires spec.backup to be configured".into(),
            );
        }
        if self.progress_deadline_seconds < 30 {
            return Err("spec.upgrade.progressDeadlineSeconds must be >= 30".into());
        }
        if self.migration_backoff_limit < 0 {
            return Err("spec.upgrade.migrationBackoffLimit must be >= 0".into());
        }
        Ok(())
    }
}

/// Cluster-level scheduled backup destination, cron schedule, and retention rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClusterBackupSpec {
    pub destination: S3BackupDestination,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    #[serde(default = "default_true")]
    pub include_s3_artifacts: bool,
    #[serde(default)]
    pub retention: BackupRetentionSpec,
}

impl ClusterBackupSpec {
    pub fn validate(&self) -> Result<(), String> {
        self.destination.validate("spec.backup.destination")?;
        if let Some(ref img) = self.tools_image {
            if img.trim().is_empty() {
                return Err("spec.backup.toolsImage must be non-empty when set".into());
            }
        }
        if let Some(ref schedule) = self.schedule {
            parse_k8s_cron(schedule).map_err(|e| format!("spec.backup.schedule invalid: {e}"))?;
        }
        self.retention.validate()?;
        Ok(())
    }
}

/// Automated retention policy for scheduled `AgiStackBackup` objects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BackupRetentionSpec {
    #[serde(default = "default_max_backups")]
    pub max_backups: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_days: Option<i32>,
}

impl Default for BackupRetentionSpec {
    fn default() -> Self {
        Self {
            max_backups: default_max_backups(),
            max_age_days: None,
        }
    }
}

impl BackupRetentionSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_backups < 0 {
            return Err("spec.backup.retention.maxBackups must be >= 0".into());
        }
        if let Some(days) = self.max_age_days {
            if days < 1 {
                return Err("spec.backup.retention.maxAgeDays must be >= 1".into());
            }
        }
        Ok(())
    }
}

/// Maintenance pause and explicit recovery token after a failed restore.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceSpec {
    #[serde(default)]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_resume_token: Option<String>,
}

/// Kubernetes Ingress configuration routing exclusively to HTTP port `8000`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngressSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tls: Vec<IngressTLS>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

impl IngressSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.hosts.is_empty() || self.hosts.iter().any(|h| h.trim().is_empty()) {
            return Err(
                "spec.ingress.hosts must contain at least one non-empty hostname when enabled"
                    .into(),
            );
        }
        Ok(())
    }
}

/// PodDisruptionBudget controls (defaults to enabled with `maxUnavailable: 1` when replicas >= 2).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PdbSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_available: Option<IntOrString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_unavailable: Option<IntOrString>,
}

impl PdbSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.min_available.is_some() && self.max_unavailable.is_some() {
            return Err("spec.pdb cannot specify both minAvailable and maxUnavailable".into());
        }
        Ok(())
    }

    pub fn is_enabled_for_replicas(&self, effective_replicas: i32) -> bool {
        self.enabled.unwrap_or(effective_replicas >= 2)
    }

    pub fn effective_max_unavailable(&self) -> Option<IntOrString> {
        if self.min_available.is_some() {
            None
        } else {
            Some(self.max_unavailable.clone().unwrap_or(IntOrString::Int(1)))
        }
    }
}

/// NetworkPolicy egress posture for `agistack-host` pods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum NetworkPolicyEgressMode {
    /// Allows DNS 53, public HTTPS 443 excluding RFC1918/link-local/IMDS `169.254.169.254/32`, plus `extraEgressRules`.
    #[default]
    RestrictedPublicHttps,
    /// Air-gapped strict mode allowing only DNS 53 and explicit `extraEgressRules`.
    DenyAllExceptExtra,
}

/// Kubernetes NetworkPolicy configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NetworkPolicySpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub egress_mode: NetworkPolicyEgressMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_namespace_selector: Option<LabelSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_pod_selector: Option<LabelSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitoring_namespace_selector: Option<LabelSelector>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_egress_rules: Vec<NetworkPolicyEgressRule>,
}

/// Internal Prometheus metrics listener and ServiceMonitor settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MonitoringSpec {
    #[serde(default = "default_metrics_port")]
    pub metrics_port: i32,
    #[serde(default)]
    pub service_monitor: ServiceMonitorSpec,
}

impl Default for MonitoringSpec {
    fn default() -> Self {
        Self {
            metrics_port: default_metrics_port(),
            service_monitor: ServiceMonitorSpec::default(),
        }
    }
}

impl MonitoringSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=65535).contains(&self.metrics_port) {
            return Err("spec.monitoring.metricsPort must be in 1..=65535".into());
        }
        if self.metrics_port == 8000 {
            return Err(
                "spec.monitoring.metricsPort cannot collide with main HTTP port 8000".into(),
            );
        }
        Ok(())
    }
}

/// Prometheus Operator ServiceMonitor settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServiceMonitorSpec {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub additional_labels: BTreeMap<String, String>,
}

/// Pod template overrides and graceful drain timing settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodSpecOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceRequirements>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_selector: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tolerations: Vec<Toleration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity: Option<Affinity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topology_spread_constraints: Vec<TopologySpreadConstraint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pod_annotations: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_account_name: Option<String>,
    #[serde(default = "default_termination_grace_period_seconds")]
    pub termination_grace_period_seconds: i64,
    #[serde(default = "default_pre_drain_seconds")]
    pub pre_drain_seconds: i64,
}

impl Default for PodSpecOverrides {
    fn default() -> Self {
        Self {
            resources: None,
            node_selector: BTreeMap::new(),
            tolerations: Vec::new(),
            affinity: None,
            topology_spread_constraints: Vec::new(),
            pod_annotations: BTreeMap::new(),
            service_account_name: None,
            termination_grace_period_seconds: default_termination_grace_period_seconds(),
            pre_drain_seconds: default_pre_drain_seconds(),
        }
    }
}

impl PodSpecOverrides {
    pub fn validate(&self) -> Result<(), String> {
        if self.termination_grace_period_seconds < 1 {
            return Err("spec.pod.terminationGracePeriodSeconds must be >= 1".into());
        }
        if self.pre_drain_seconds < 0 {
            return Err("spec.pod.preDrainSeconds must be >= 0".into());
        }
        if self.pre_drain_seconds.saturating_mul(2) >= self.termination_grace_period_seconds {
            return Err(
                "spec.pod.preDrainSeconds * 2 must be strictly less than spec.pod.terminationGracePeriodSeconds to cover both the preStop sleep and host pre-drain sleep phases"
                    .into(),
            );
        }
        Ok(())
    }
}

/// High-level lifecycle phase of an `AgiStackCluster`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ClusterPhase {
    #[default]
    Provisioning,
    Ready,
    Upgrading,
    Maintenance,
    Degraded,
    Failed,
}

/// Upgrade state-machine phase of an `AgiStackCluster`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum UpgradePhase {
    #[default]
    Idle,
    PreUpgradeBackup,
    Migrating,
    RollingOut,
    Verifying,
    Failed,
}

/// Observed status of an `AgiStackCluster`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgiStackClusterStatus {
    #[serde(default)]
    pub phase: ClusterPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_image: Option<String>,
    #[serde(default)]
    pub upgrade_phase: UpgradePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_migration_job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pre_upgrade_backup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_resume_token: Option<String>,
    #[serde(default)]
    pub ready_replicas: i32,
    #[serde(default)]
    pub desired_replicas: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scheduled_backup_time: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
