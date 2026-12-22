//! Pure, deterministic Kubernetes resource builders for `agistack.io/v1alpha1`.

pub mod deployment;
pub mod jobs;
pub mod network;
pub mod scaling;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_net_jobs;

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    Capabilities, EnvVar, EnvVarSource, LocalObjectReference, ObjectFieldSelector,
    PodSecurityContext, SeccompProfile, SecretKeySelector, SecurityContext,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::{Resource, ResourceExt};

use crate::crd::{AgiStackCluster, S3StorageSpec, SecretKeyRef};

pub use deployment::{build_deployment, DeploymentBuildOpts};
pub use jobs::{
    build_backup_job, build_migration_job, build_restore_job, ENV_BACKUP_ID, ENV_BACKUP_INCLUDE_S3,
    ENV_BACKUP_S3_ACCESS_KEY, ENV_BACKUP_S3_BUCKET, ENV_BACKUP_S3_ENDPOINT,
    ENV_BACKUP_S3_ENSURE_BUCKET, ENV_BACKUP_S3_FORCE_PATH_STYLE, ENV_BACKUP_S3_PREFIX,
    ENV_BACKUP_S3_REGION, ENV_BACKUP_S3_SECRET_KEY, ENV_BACKUP_S3_SESSION_TOKEN, ENV_CLUSTER_IMAGE,
    ENV_CLUSTER_NAME, ENV_CLUSTER_NAMESPACE, ENV_DATABASE_URL, ENV_MIGRATE_TIMEOUT_SECS,
    ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH, ENV_RESTORE_MANIFEST_KEY, ENV_RESTORE_NAME,
    ENV_RESTORE_PURGE_S3_PREFIX, ENV_RESTORE_S3_ARTIFACTS, ENV_RESTORE_VALIDATE_ONLY,
    ENV_SCRATCH_DIR, ENV_SOURCE_S3_ACCESS_KEY, ENV_SOURCE_S3_BUCKET, ENV_SOURCE_S3_ENDPOINT,
    ENV_SOURCE_S3_ENSURE_BUCKET, ENV_SOURCE_S3_FORCE_PATH_STYLE, ENV_SOURCE_S3_KEY_PREFIX,
    ENV_SOURCE_S3_REGION, ENV_SOURCE_S3_SECRET_KEY, ENV_SOURCE_S3_SESSION_TOKEN,
    ENV_TERMINATION_LOG_PATH, ENV_VAULT_MASTER_KEY,
};
pub use network::{build_ingress, build_network_policy, build_service, build_service_monitor};
pub use scaling::{build_hpa, build_pdb};

pub const FIELD_MANAGER: &str = "agistack-operator";
pub const MANAGED_BY_VALUE: &str = "agistack-operator";
pub const APP_NAME_VALUE: &str = "agistack";
pub const COMPONENT_HOST: &str = "host";
pub const COMPONENT_MIGRATION: &str = "migration";
pub const COMPONENT_BACKUP: &str = "backup";
pub const COMPONENT_RESTORE: &str = "restore";
pub const COMPONENT_RESTORE_VALIDATE: &str = "restore-validate";

pub const HTTP_PORT: i32 = 8000;
pub const HTTP_PORT_NAME: &str = "http";
pub const METRICS_PORT_NAME: &str = "metrics";
pub const NON_ROOT_UID: i64 = 10001;

pub const WEB_DIST_PATH: &str = "/srv/agistack/web-dist";
pub const DATA_DIR_PATH: &str = "/var/lib/agistack/data";
pub const WORKSPACE_DIR_PATH: &str = "/var/lib/agistack/workspace";
pub const SEED_PLUGINS_DIR_PATH: &str = "/var/lib/agistack/seed-plugins";
pub const SCRATCH_TMP_PATH: &str = "/tmp";
pub const TERMINATION_LOG_PATH: &str = "/dev/termination-log";

fn is_valid_k8s_label_value(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    let bytes = value.as_bytes();
    if bytes.len() > 63 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Sanitize a Kubernetes resource name (up to 253 chars) into a deterministic, valid
/// Kubernetes label value (`<= 63` chars matching `^(([A-Za-z0-9][-A-Za-z0-9_.]*)?[A-Za-z0-9])?$`).
pub fn sanitize_k8s_label_value(raw: &str) -> String {
    if is_valid_k8s_label_value(raw) {
        return raw.to_string();
    }

    let hash = crate::backup_exec::sha256_bytes_hex(raw.as_bytes());
    let digest = &hash[..8];

    let mut sanitized = String::with_capacity(raw.len().min(63));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            sanitized.push(ch);
        } else {
            sanitized.push('-');
        }
    }
    let trimmed_start = sanitized.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    let truncated = if trimmed_start.len() > 54 {
        &trimmed_start[..54]
    } else {
        trimmed_start
    };
    let prefix = truncated.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());

    if prefix.is_empty() {
        digest.to_string()
    } else {
        format!("{prefix}-{digest}")
    }
}

/// Canonical name for cluster-scoped Deployment, Service, Ingress, HPA, PDB, NetworkPolicy, and ServiceMonitor.
pub fn cluster_resource_name(cluster: &AgiStackCluster) -> String {
    cluster.name_any()
}

/// Immutable selector labels shared across Deployment, Service, PDB, NetworkPolicy, and ServiceMonitor.
pub fn selector_labels(cluster: &AgiStackCluster) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            APP_NAME_VALUE.to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            sanitize_k8s_label_value(&cluster.name_any()),
        ),
        (
            "app.kubernetes.io/component".to_string(),
            COMPONENT_HOST.to_string(),
        ),
    ])
}

/// Standard Kubernetes labels for an operator-managed resource belonging to `cluster`.
pub fn common_labels(cluster: &AgiStackCluster, component: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "app.kubernetes.io/name".to_string(),
            APP_NAME_VALUE.to_string(),
        ),
        (
            "app.kubernetes.io/instance".to_string(),
            sanitize_k8s_label_value(&cluster.name_any()),
        ),
        (
            "app.kubernetes.io/component".to_string(),
            component.to_string(),
        ),
        (
            "app.kubernetes.io/managed-by".to_string(),
            MANAGED_BY_VALUE.to_string(),
        ),
    ])
}

/// Build a single-element `controller: true` `OwnerReference` list when `owner` has a populated UID and name.
pub fn controller_owner_refs<R>(owner: &R) -> Option<Vec<OwnerReference>>
where
    R: Resource<DynamicType = ()>,
{
    owner
        .controller_owner_ref(&())
        .filter(|oref| !oref.uid.trim().is_empty() && !oref.name.trim().is_empty())
        .map(|oref| vec![oref])
}

/// Non-root pod security context for hardened workloads (`uid/gid/fsGroup 10001`, `RuntimeDefault`).
pub fn hardened_pod_security_context() -> PodSecurityContext {
    PodSecurityContext {
        run_as_non_root: Some(true),
        run_as_user: Some(NON_ROOT_UID),
        run_as_group: Some(NON_ROOT_UID),
        fs_group: Some(NON_ROOT_UID),
        seccomp_profile: Some(SeccompProfile {
            type_: "RuntimeDefault".to_string(),
            localhost_profile: None,
        }),
        ..Default::default()
    }
}

/// Non-root container security context (`uid/gid 10001`, no privilege escalation, drop `ALL`, `RuntimeDefault`).
pub fn hardened_container_security_context() -> SecurityContext {
    SecurityContext {
        run_as_non_root: Some(true),
        run_as_user: Some(NON_ROOT_UID),
        run_as_group: Some(NON_ROOT_UID),
        allow_privilege_escalation: Some(false),
        capabilities: Some(Capabilities {
            drop: Some(vec!["ALL".to_string()]),
            add: None,
        }),
        seccomp_profile: Some(SeccompProfile {
            type_: "RuntimeDefault".to_string(),
            localhost_profile: None,
        }),
        ..Default::default()
    }
}

pub(crate) fn trimmed_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn image_pull_secrets(cluster: &AgiStackCluster) -> Option<Vec<LocalObjectReference>> {
    let secrets: Vec<LocalObjectReference> = cluster
        .spec
        .image
        .pull_secrets
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|name| LocalObjectReference {
            name: name.to_string(),
        })
        .collect();
    if secrets.is_empty() {
        None
    } else {
        Some(secrets)
    }
}

pub(crate) fn env_plain(name: &str, value: impl Into<String>) -> EnvVar {
    EnvVar {
        name: name.to_string(),
        value: Some(value.into()),
        value_from: None,
    }
}

pub(crate) fn env_secret(name: &str, secret_ref: &SecretKeyRef) -> EnvVar {
    env_secret_key(name, &secret_ref.name, &secret_ref.key)
}

pub(crate) fn env_secret_key(name: &str, secret_name: &str, key: &str) -> EnvVar {
    EnvVar {
        name: name.to_string(),
        value: None,
        value_from: Some(EnvVarSource {
            secret_key_ref: Some(SecretKeySelector {
                name: secret_name.trim().to_string(),
                key: key.trim().to_string(),
                optional: None,
            }),
            ..Default::default()
        }),
    }
}

pub(crate) fn env_field_ref(name: &str, field_path: &str) -> EnvVar {
    EnvVar {
        name: name.to_string(),
        value: None,
        value_from: Some(EnvVarSource {
            field_ref: Some(ObjectFieldSelector {
                api_version: None,
                field_path: field_path.to_string(),
            }),
            ..Default::default()
        }),
    }
}

pub(crate) fn push_source_s3_env(env: &mut Vec<EnvVar>, s3: &S3StorageSpec) {
    env.push(env_plain(ENV_SOURCE_S3_BUCKET, s3.bucket.trim()));
    if let Some(endpoint) = trimmed_opt(s3.endpoint.as_deref()) {
        env.push(env_plain(ENV_SOURCE_S3_ENDPOINT, endpoint));
    }
    if let Some(region) = trimmed_opt(s3.region.as_deref()) {
        env.push(env_plain(ENV_SOURCE_S3_REGION, region));
    }
    if let Some(prefix) = trimmed_opt(s3.key_prefix.as_deref()) {
        env.push(env_plain(ENV_SOURCE_S3_KEY_PREFIX, prefix));
    }
    env.push(env_plain(
        ENV_SOURCE_S3_FORCE_PATH_STYLE,
        if s3.force_path_style { "true" } else { "false" },
    ));
    env.push(env_plain(
        ENV_SOURCE_S3_ENSURE_BUCKET,
        if s3.ensure_bucket { "true" } else { "false" },
    ));
    env.push(env_secret_key(
        ENV_SOURCE_S3_ACCESS_KEY,
        &s3.credentials_secret_ref.name,
        &s3.credentials_secret_ref.access_key_id_key,
    ));
    env.push(env_secret_key(
        ENV_SOURCE_S3_SECRET_KEY,
        &s3.credentials_secret_ref.name,
        &s3.credentials_secret_ref.secret_access_key_key,
    ));
    if let Some(session_key) = trimmed_opt(s3.credentials_secret_ref.session_token_key.as_deref()) {
        env.push(env_secret_key(
            ENV_SOURCE_S3_SESSION_TOKEN,
            &s3.credentials_secret_ref.name,
            &session_key,
        ));
    }
}
