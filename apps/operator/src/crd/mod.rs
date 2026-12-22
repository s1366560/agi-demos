//! `agistack.io/v1alpha1` CRDs, validation helpers, and deterministic YAML rendering.

pub mod backup;
pub mod cluster;
pub mod cluster_ops;
pub mod restore;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::str::FromStr;

use agistack_storage_s3::{validate_bucket_name, validate_endpoint_url, validate_key_prefix};
use chrono::Utc;
use kube::CustomResourceExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use backup::*;
pub use cluster::*;
pub use restore::*;

pub const API_GROUP: &str = "agistack.io";
pub const API_VERSION: &str = "v1alpha1";
pub const BACKUP_CLEANUP_FINALIZER: &str = "backup.agistack.io/s3-cleanup";
pub const CLUSTER_CRD_FILE: &str = "agistackclusters.yaml";
pub const BACKUP_CRD_FILE: &str = "agistackbackups.yaml";
pub const RESTORE_CRD_FILE: &str = "agistackrestores.yaml";

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) fn default_active_deadline_seconds() -> i64 {
    3600
}

fn default_s3_access_key_id_key() -> String {
    "accessKeyId".to_string()
}

fn default_s3_secret_access_key_key() -> String {
    "secretAccessKey".to_string()
}

/// Standard Kubernetes condition entry stored in `.status.conditions[]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// Condition type in CamelCase (e.g. `Ready`, `Upgrading`, `Degraded`).
    #[serde(rename = "type")]
    pub type_: String,
    /// Condition status: `True`, `False`, or `Unknown`.
    pub status: String,
    /// Programmatic CamelCase reason identifier.
    pub reason: String,
    /// Human-readable details about the last transition.
    pub message: String,
    /// `.metadata.generation` observed when this condition was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// RFC 3339 timestamp of the last status transition.
    pub last_transition_time: String,
}

impl Condition {
    /// Construct a condition stamped with the current UTC RFC 3339 timestamp.
    pub fn now(
        type_: impl Into<String>,
        status: impl Into<String>,
        reason: impl Into<String>,
        message: impl Into<String>,
        observed_generation: Option<i64>,
    ) -> Self {
        Self {
            type_: type_.into(),
            status: status.into(),
            reason: reason.into(),
            message: message.into(),
            observed_generation,
            last_transition_time: Utc::now().to_rfc3339(),
        }
    }
}

/// Insert or update a condition by `type`, preserving `lastTransitionTime` when `status` is unchanged.
pub fn upsert_condition(conditions: &mut Vec<Condition>, mut next: Condition) {
    if let Some(existing) = conditions.iter_mut().find(|c| c.type_ == next.type_) {
        if existing.status == next.status {
            next.last_transition_time = existing.last_transition_time.clone();
        }
        *existing = next;
    } else {
        conditions.push(next);
    }
}

/// Reference to a single key inside a Kubernetes Secret in the same namespace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyRef {
    pub name: String,
    pub key: String,
}

impl SecretKeyRef {
    pub fn validate(&self, field: &str) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(format!("{field}.name must be non-empty"));
        }
        if self.key.trim().is_empty() {
            return Err(format!("{field}.key must be non-empty"));
        }
        Ok(())
    }
}

/// Reference to a Kubernetes Secret storing S3 access credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct S3CredentialsSecretRef {
    /// Name of the Secret in the same namespace.
    pub name: String,
    /// Key containing the S3 access key ID (default `accessKeyId`).
    #[serde(default = "default_s3_access_key_id_key")]
    pub access_key_id_key: String,
    /// Key containing the S3 secret access key (default `secretAccessKey`).
    #[serde(default = "default_s3_secret_access_key_key")]
    pub secret_access_key_key: String,
    /// Optional key containing a temporary S3 session token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_token_key: Option<String>,
}

impl S3CredentialsSecretRef {
    pub fn validate(&self, field: &str) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(format!("{field}.name must be non-empty"));
        }
        if self.access_key_id_key.trim().is_empty() {
            return Err(format!("{field}.accessKeyIdKey must be non-empty"));
        }
        if self.secret_access_key_key.trim().is_empty() {
            return Err(format!("{field}.secretAccessKeyKey must be non-empty"));
        }
        if let Some(ref key) = self.session_token_key {
            if key.trim().is_empty() {
                return Err(format!(
                    "{field}.sessionTokenKey must be non-empty when set"
                ));
            }
        }
        Ok(())
    }
}

/// S3-compatible bucket and prefix target for backups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct S3BackupDestination {
    pub bucket: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default)]
    pub force_path_style: bool,
    #[serde(default)]
    pub ensure_bucket: bool,
    pub credentials_secret_ref: S3CredentialsSecretRef,
}

impl S3BackupDestination {
    pub fn validate(&self, field: &str) -> Result<(), String> {
        validate_bucket_name(&self.bucket).map_err(|e| format!("{field}.bucket invalid: {e}"))?;
        if let Some(ref ep) = self.endpoint {
            validate_endpoint_url(ep).map_err(|e| format!("{field}.endpoint invalid: {e}"))?;
        }
        if let Some(ref region) = self.region {
            if region.trim().is_empty() {
                return Err(format!("{field}.region must be non-empty when set"));
            }
        }
        if let Some(ref prefix) = self.prefix {
            validate_key_prefix(prefix).map_err(|e| format!("{field}.prefix invalid: {e}"))?;
        }
        self.credentials_secret_ref
            .validate(&format!("{field}.credentialsSecretRef"))?;
        Ok(())
    }
}

fn translate_k8s_dow_field(field: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for item in field.split(',') {
        let (base, step) = match item.split_once('/') {
            Some((b, s)) => (b, Some(s)),
            None => (item, None),
        };
        let translated_base = if base == "*" || base == "?" {
            base.to_string()
        } else if let Some((start_raw, end_raw)) = base.split_once('-') {
            if start_raw.chars().all(|c| c.is_ascii_digit())
                && end_raw.chars().all(|c| c.is_ascii_digit())
                && !start_raw.is_empty()
                && !end_raw.is_empty()
            {
                let start: u32 = start_raw
                    .parse()
                    .map_err(|_| format!("invalid day-of-week range '{item}'"))?;
                let end: u32 = end_raw
                    .parse()
                    .map_err(|_| format!("invalid day-of-week range '{item}'"))?;
                if start > 7 || end > 7 || start > end {
                    return Err(format!("day-of-week range '{item}' out of 0..=7 bounds"));
                }
                if start == 0 && end == 7 {
                    "1-7".to_string()
                } else if end == 7 {
                    if let Some(step_raw) = step {
                        let step_val: u32 = step_raw
                            .parse()
                            .map_err(|_| format!("invalid day-of-week step '{item}'"))?;
                        if step_val == 0 {
                            return Err(format!("day-of-week step must be >= 1 in '{item}'"));
                        }
                        let mut expanded = Vec::new();
                        let mut d = start;
                        while d <= end {
                            let mapped = if d == 7 { 1 } else { d + 1 };
                            expanded.push(mapped.to_string());
                            d += step_val;
                        }
                        parts.push(expanded.join(","));
                        continue;
                    } else if start == 7 {
                        "1".to_string()
                    } else {
                        parts.push(format!("{}-7,1", start + 1));
                        continue;
                    }
                } else {
                    format!("{}-{}", start + 1, end + 1)
                }
            } else {
                base.to_string()
            }
        } else if !base.is_empty() && base.chars().all(|c| c.is_ascii_digit()) {
            let day: u32 = base
                .parse()
                .map_err(|_| format!("invalid day-of-week value '{item}'"))?;
            if day > 7 {
                return Err(format!("day-of-week '{day}' out of 0..=7 bounds"));
            }
            let mapped = if day == 0 || day == 7 { 1 } else { day + 1 };
            mapped.to_string()
        } else {
            base.to_string()
        };

        if let Some(step_raw) = step {
            parts.push(format!("{translated_base}/{step_raw}"));
        } else {
            parts.push(translated_base);
        }
    }
    Ok(parts.join(","))
}

/// Parse and validate a standard 5-field Kubernetes cron expression (`min hour dom month dow`).
///
/// Normalizes to the 6-field syntax expected by the `cron` crate by prepending leading
/// seconds (`0`) and translating POSIX numeric day-of-week ordinals (`0`/`7`=Sun, `1`=Mon..`6`=Sat)
/// to the `cron` crate's `1`=Sun..`7`=Sat convention.
pub fn parse_k8s_cron(expr: &str) -> Result<cron::Schedule, String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "expected a standard 5-field Kubernetes cron expression (minute hour dom month dow), got {} field(s)",
            fields.len()
        ));
    }
    let dow = translate_k8s_dow_field(fields[4])?;
    let normalized = format!(
        "0 {} {} {} {} {}",
        fields[0], fields[1], fields[2], fields[3], dow
    );
    cron::Schedule::from_str(&normalized)
        .map_err(|err| format!("invalid cron expression '{expr}': {err}"))
}

fn normalize_s3_prefix_segments(prefix: Option<&str>) -> Result<Vec<&str>, String> {
    let Some(raw) = prefix else {
        return Ok(Vec::new());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|&seg| seg == "." || seg == "..") {
        return Err(format!(
            "S3 prefix '{raw}' must not contain '.' or '..' path traversal segments"
        ));
    }
    Ok(segments)
}

/// Verify that opting into `purgeS3PrefixBeforeRestore` cannot wipe an entire bucket or
/// overlap with the backup source prefix on the same S3 bucket.
pub fn validate_disjoint_s3_prefixes(
    source_bucket: &str,
    source_prefix: Option<&str>,
    backup_bucket: &str,
    backup_prefix: Option<&str>,
    purge_before_restore: bool,
) -> Result<(), String> {
    if !purge_before_restore {
        return Ok(());
    }
    let src_segments = normalize_s3_prefix_segments(source_prefix)?;
    if src_segments.is_empty() {
        return Err(
            "purgeS3PrefixBeforeRestore requires a non-empty storage.s3.keyPrefix to avoid wiping the entire bucket"
                .into(),
        );
    }
    if source_bucket.trim() != backup_bucket.trim() {
        return Ok(());
    }
    let dst_segments = normalize_s3_prefix_segments(backup_prefix)?;
    if dst_segments.is_empty() {
        return Err(format!(
            "purgeS3PrefixBeforeRestore is unsafe: source bucket '{}' shares the same bucket as a root-level backup destination",
            source_bucket.trim()
        ));
    }
    if src_segments.starts_with(&dst_segments) || dst_segments.starts_with(&src_segments) {
        return Err(format!(
            "purgeS3PrefixBeforeRestore is unsafe: storage.s3.keyPrefix '{}' overlaps with backup prefix '{}' in bucket '{}'",
            src_segments.join("/"),
            dst_segments.join("/"),
            source_bucket.trim()
        ));
    }
    Ok(())
}

fn serialize_crd_yaml<T: CustomResourceExt>() -> Result<String, String> {
    let crd = T::crd();
    let raw = serde_yaml::to_string(&crd)
        .map_err(|err| format!("failed to serialize CRD '{}': {err}", T::crd_name()))?;
    let trimmed = raw.strip_prefix("---\n").unwrap_or(&raw);
    let mut out = trimmed.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Render all 3 `agistack.io/v1alpha1` CRDs as deterministic individual YAML files.
pub fn render_crd_files() -> Result<BTreeMap<&'static str, String>, String> {
    let mut files = BTreeMap::new();
    files.insert(CLUSTER_CRD_FILE, serialize_crd_yaml::<AgiStackCluster>()?);
    files.insert(BACKUP_CRD_FILE, serialize_crd_yaml::<AgiStackBackup>()?);
    files.insert(RESTORE_CRD_FILE, serialize_crd_yaml::<AgiStackRestore>()?);
    Ok(files)
}

/// Render all 3 `agistack.io/v1alpha1` CRDs as a canonical multi-document YAML stream.
pub fn render_crds_yaml() -> Result<String, String> {
    let files = render_crd_files()?;
    let ordered = [CLUSTER_CRD_FILE, BACKUP_CRD_FILE, RESTORE_CRD_FILE];
    let mut out = String::new();
    for (idx, name) in ordered.iter().enumerate() {
        if idx > 0 {
            out.push_str("---\n");
        }
        let body = files
            .get(name)
            .ok_or_else(|| format!("missing rendered CRD file '{name}'"))?;
        out.push_str(body);
    }
    Ok(out)
}
