//! Kubernetes reconciler state machines for `AgiStackCluster`, `AgiStackBackup`, and `AgiStackRestore`.

pub mod backup;
pub mod cluster;
mod cluster_schedule;
mod cluster_upgrade;
#[cfg(test)]
pub mod fake_k8s;
pub mod k8s_port;
pub mod remote_cleaner;
pub mod restore;
mod restore_phases;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cluster;
#[cfg(test)]
mod tests_regressions;
#[cfg(test)]
mod tests_restore;

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;

use crate::backup_exec::{sha256_bytes_hex, TerminationSummary};
use crate::crd::{AgiStackRestore, Condition, RestorePhase};

pub use backup::reconcile_backup;
pub use cluster::reconcile_cluster;
pub use k8s_port::{K8sApiPort, K8sEventSpec, K8sEventType, KubeApiPort};
pub use remote_cleaner::{RemoteBackupCleaner, S3RemoteBackupCleaner};
pub use restore::reconcile_restore;

/// Default runner image used when neither a backup/restore CR nor cluster spec overrides `toolsImage`.
pub const DEFAULT_BACKUP_TOOLS_IMAGE: &str = "ghcr.io/s1366560/agistack-backup:latest";

/// Label tagging how an `AgiStackBackup` was triggered (`scheduled` or `pre-upgrade`).
pub const BACKUP_TRIGGER_LABEL: &str = "agistack.io/backup-trigger";
pub const BACKUP_TRIGGER_SCHEDULED: &str = "scheduled";
pub const BACKUP_TRIGGER_PRE_UPGRADE: &str = "pre-upgrade";

/// Label linking operator-created backup CRs back to their `AgiStackCluster`.
pub const CLUSTER_REF_LABEL: &str = "agistack.io/cluster";

/// Static operator configuration injected into reconciler state machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControllerConfig {
    pub default_backup_tools_image: String,
}

impl Default for ControllerConfig {
    fn default() -> Self {
        Self {
            default_backup_tools_image: DEFAULT_BACKUP_TOOLS_IMAGE.to_string(),
        }
    }
}

/// Requeue directive returned by every reconciler turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileDecision {
    RequeueAfter(Duration),
    AwaitChange,
}

/// Error returned by reconcilers and [`K8sApiPort`] implementations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControllerError {
    Api(String),
    Conflict(String),
    Validation(String),
    S3Cleanup(String),
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(msg) => write!(f, "kubernetes API error: {msg}"),
            Self::Conflict(msg) => write!(f, "kubernetes resource conflict: {msg}"),
            Self::Validation(msg) => write!(f, "validation error: {msg}"),
            Self::S3Cleanup(msg) => write!(f, "remote S3 backup cleanup error: {msg}"),
        }
    }
}

impl std::error::Error for ControllerError {}

pub(crate) fn condition_at(
    type_: impl Into<String>,
    status: impl Into<String>,
    reason: impl Into<String>,
    message: impl Into<String>,
    observed_generation: Option<i64>,
    now: DateTime<Utc>,
) -> Condition {
    Condition {
        type_: type_.into(),
        status: status.into(),
        reason: reason.into(),
        message: message.into(),
        observed_generation,
        last_transition_time: now.to_rfc3339(),
    }
}

pub(crate) fn jiff_time_to_utc(time: &Time) -> Option<DateTime<Utc>> {
    let secs = time.0.as_second();
    let nanos = u32::try_from(time.0.subsec_nanosecond()).unwrap_or(0);
    DateTime::<Utc>::from_timestamp(secs, nanos)
}

pub(crate) fn short_hash8(seed: &str) -> String {
    let full = sha256_bytes_hex(seed.as_bytes());
    full[..8].to_string()
}

/// Build a valid RFC 1123 DNS label (lowercase alphanumeric + `-`, <= 63 chars).
///
/// Appends `-<hash8>` from `unique_seed` when `unique_seed` is non-empty or when truncation is
/// required, guaranteeing deterministic idempotent names without exceeding 63 characters.
pub(crate) fn make_k8s_name(base: &str, unique_seed: &str) -> String {
    let mut cleaned = String::with_capacity(base.len());
    let mut last_dash = false;
    for ch in base.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            cleaned.push(lower);
            last_dash = false;
        } else if !last_dash && !cleaned.is_empty() {
            cleaned.push('-');
            last_dash = true;
        }
    }
    let cleaned = cleaned.trim_matches('-');
    let prefix = if cleaned.is_empty() {
        "agistack"
    } else {
        cleaned
    };

    if unique_seed.is_empty() && prefix.len() <= 63 {
        return prefix.to_string();
    }

    let hash_input = if unique_seed.is_empty() {
        base
    } else {
        unique_seed
    };
    let hash = short_hash8(hash_input);
    let max_prefix_len = 63usize.saturating_sub(hash.len() + 1);
    let truncated = if prefix.len() > max_prefix_len {
        prefix[..max_prefix_len].trim_end_matches('-')
    } else {
        prefix
    };
    let safe_prefix = if truncated.is_empty() {
        "agistack"
    } else {
        truncated
    };
    format!("{safe_prefix}-{hash}")
}

pub(crate) fn resolve_tools_image(
    override_img: Option<&str>,
    cluster_img: Option<&str>,
    config: &ControllerConfig,
) -> String {
    override_img
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| cluster_img.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| config.default_backup_tools_image.trim())
        .to_string()
}

pub(crate) fn is_job_succeeded(job: &Job) -> bool {
    let Some(status) = job.status.as_ref() else {
        return false;
    };
    if let Some(ref conditions) = status.conditions {
        if conditions
            .iter()
            .any(|c| c.type_ == "Complete" && c.status == "True")
        {
            return true;
        }
    }
    status.succeeded.unwrap_or(0) > 0
}

pub(crate) fn is_job_failed(job: &Job) -> bool {
    let Some(status) = job.status.as_ref() else {
        return false;
    };
    if let Some(ref conditions) = status.conditions {
        if conditions
            .iter()
            .any(|c| c.type_ == "Failed" && c.status == "True")
        {
            return true;
        }
    }
    let backoff_limit = job.spec.as_ref().and_then(|s| s.backoff_limit).unwrap_or(0);
    status.failed.unwrap_or(0) > backoff_limit
}

pub(crate) fn job_failure_reason(job: &Job) -> Option<String> {
    let status = job.status.as_ref()?;
    if let Some(ref conditions) = status.conditions {
        if let Some(cond) = conditions
            .iter()
            .find(|c| c.type_ == "Failed" && c.status == "True")
        {
            let msg = cond.message.as_deref().unwrap_or("").trim();
            let reason = cond.reason.as_deref().unwrap_or("").trim();
            if !msg.is_empty() {
                return Some(msg.to_string());
            }
            if !reason.is_empty() {
                return Some(reason.to_string());
            }
        }
    }
    None
}

pub(crate) fn parse_termination_summary(raw: Option<&str>) -> Option<TerminationSummary> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    serde_json::from_str::<TerminationSummary>(text).ok()
}

pub(crate) fn is_restore_active(restore: &AgiStackRestore) -> bool {
    if restore.metadata.deletion_timestamp.is_some() {
        return false;
    }
    let phase = restore
        .status
        .as_ref()
        .map(|s| s.phase)
        .unwrap_or(RestorePhase::Pending);
    !matches!(phase, RestorePhase::Succeeded | RestorePhase::Failed)
}

pub(crate) fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes <= 3 {
        return ".".repeat(max_bytes);
    }
    let mut end = max_bytes - 3;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &input[..end])
}
