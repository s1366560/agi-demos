//! Pure Migration, Backup, Validate, and Restore Job builders and shared env contract constants.
//!
//! All credentials and connection strings are injected strictly via Kubernetes `secretKeyRef`
//! environment variables; Job `command`/`args` contain zero secret material.

use std::collections::BTreeMap;

use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    Container, EmptyDirVolumeSource, EnvVar, PodSpec, PodTemplateSpec, Volume, VolumeMount,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use kube::ResourceExt;

use crate::crd::{AgiStackBackup, AgiStackCluster, AgiStackRestore, S3BackupDestination};

use super::{
    common_labels, controller_owner_refs, env_plain, env_secret, env_secret_key,
    hardened_container_security_context, hardened_pod_security_context, image_pull_secrets,
    push_source_s3_env, sanitize_k8s_label_value, trimmed_opt, COMPONENT_BACKUP,
    COMPONENT_MIGRATION, COMPONENT_RESTORE, COMPONENT_RESTORE_VALIDATE, SCRATCH_TMP_PATH,
    TERMINATION_LOG_PATH,
};

// Shared environment variable contract imported by `backup_exec` (`backup-exec` / `restore-exec`).
pub const ENV_DATABASE_URL: &str = "DATABASE_URL";
pub const ENV_MIGRATE_TIMEOUT_SECS: &str = "AGISTACK_MIGRATE_TIMEOUT_SECS";
pub const ENV_VAULT_MASTER_KEY: &str = "AGISTACK_VAULT_MASTER_KEY";
pub const ENV_CLUSTER_NAME: &str = "AGISTACK_CLUSTER_NAME";
pub const ENV_CLUSTER_NAMESPACE: &str = "AGISTACK_CLUSTER_NAMESPACE";
pub const ENV_CLUSTER_IMAGE: &str = "AGISTACK_CLUSTER_IMAGE";
pub const ENV_BACKUP_ID: &str = "AGISTACK_BACKUP_ID";
pub const ENV_BACKUP_INCLUDE_S3: &str = "AGISTACK_BACKUP_INCLUDE_S3";
pub const ENV_SOURCE_S3_BUCKET: &str = "AGISTACK_S3_BUCKET";
pub const ENV_SOURCE_S3_ENDPOINT: &str = "AGISTACK_S3_ENDPOINT";
pub const ENV_SOURCE_S3_REGION: &str = "AGISTACK_S3_REGION";
pub const ENV_SOURCE_S3_KEY_PREFIX: &str = "AGISTACK_S3_KEY_PREFIX";
pub const ENV_SOURCE_S3_FORCE_PATH_STYLE: &str = "AGISTACK_S3_FORCE_PATH_STYLE";
pub const ENV_SOURCE_S3_ENSURE_BUCKET: &str = "AGISTACK_S3_ENSURE_BUCKET";
pub const ENV_SOURCE_S3_ACCESS_KEY: &str = "AGISTACK_S3_ACCESS_KEY";
pub const ENV_SOURCE_S3_SECRET_KEY: &str = "AGISTACK_S3_SECRET_KEY";
pub const ENV_SOURCE_S3_SESSION_TOKEN: &str = "AGISTACK_S3_SESSION_TOKEN";
pub const ENV_BACKUP_S3_BUCKET: &str = "AGISTACK_BACKUP_S3_BUCKET";
pub const ENV_BACKUP_S3_ENDPOINT: &str = "AGISTACK_BACKUP_S3_ENDPOINT";
pub const ENV_BACKUP_S3_REGION: &str = "AGISTACK_BACKUP_S3_REGION";
pub const ENV_BACKUP_S3_PREFIX: &str = "AGISTACK_BACKUP_S3_PREFIX";
pub const ENV_BACKUP_S3_FORCE_PATH_STYLE: &str = "AGISTACK_BACKUP_S3_FORCE_PATH_STYLE";
pub const ENV_BACKUP_S3_ENSURE_BUCKET: &str = "AGISTACK_BACKUP_S3_ENSURE_BUCKET";
pub const ENV_BACKUP_S3_ACCESS_KEY: &str = "AGISTACK_BACKUP_S3_ACCESS_KEY";
pub const ENV_BACKUP_S3_SECRET_KEY: &str = "AGISTACK_BACKUP_S3_SECRET_KEY";
pub const ENV_BACKUP_S3_SESSION_TOKEN: &str = "AGISTACK_BACKUP_S3_SESSION_TOKEN";
pub const ENV_RESTORE_NAME: &str = "AGISTACK_RESTORE_NAME";
pub const ENV_RESTORE_MANIFEST_KEY: &str = "AGISTACK_RESTORE_MANIFEST_KEY";
pub const ENV_RESTORE_S3_ARTIFACTS: &str = "AGISTACK_RESTORE_S3_ARTIFACTS";
pub const ENV_RESTORE_PURGE_S3_PREFIX: &str = "AGISTACK_RESTORE_PURGE_S3_PREFIX";
pub const ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH: &str =
    "AGISTACK_RESTORE_IGNORE_VAULT_KEY_MISMATCH";
pub const ENV_RESTORE_VALIDATE_ONLY: &str = "AGISTACK_RESTORE_VALIDATE_ONLY";
pub const ENV_SCRATCH_DIR: &str = "AGISTACK_SCRATCH_DIR";
pub const ENV_TERMINATION_LOG_PATH: &str = "AGISTACK_TERMINATION_LOG_PATH";

const VOLUME_TMP: &str = "tmp";

/// Build the pre-rollout / post-restore PostgreSQL schema migration Job (`agistack-host migrate`).
pub fn build_migration_job(cluster: &AgiStackCluster, target_image: &str, job_name: &str) -> Job {
    let timeout_secs = cluster
        .spec
        .upgrade
        .progress_deadline_seconds
        .clamp(10, 1800);
    let env = vec![
        env_secret(
            ENV_DATABASE_URL,
            &cluster.spec.storage.postgres.url_secret_ref,
        ),
        env_plain(ENV_MIGRATE_TIMEOUT_SECS, timeout_secs.to_string()),
    ];

    build_hardened_job(HardenedJobSpec {
        job_name,
        namespace: cluster.namespace(),
        labels: common_labels(cluster, COMPONENT_MIGRATION),
        annotations: BTreeMap::new(),
        owner_references: controller_owner_refs(cluster),
        cluster,
        container_name: "migrate",
        image: target_image.trim(),
        args: vec!["migrate".to_string()],
        env,
        backoff_limit: cluster.spec.upgrade.migration_backoff_limit,
        active_deadline_seconds: i64::from(cluster.spec.upgrade.progress_deadline_seconds),
    })
}

/// Build the `agistack-operator backup-exec` Job for an `AgiStackBackup`.
pub fn build_backup_job(
    cluster: &AgiStackCluster,
    backup: &AgiStackBackup,
    dest: &S3BackupDestination,
    tools_image: &str,
    job_name: &str,
) -> Job {
    let cluster_image = cluster
        .status
        .as_ref()
        .and_then(|s| trimmed_opt(s.current_image.as_deref()))
        .unwrap_or_else(|| cluster.spec.image.resolved_image());
    let cluster_namespace = cluster.namespace().unwrap_or_else(|| "default".to_string());
    let backup_name = backup.name_any();

    let mut env = vec![
        env_plain(ENV_BACKUP_ID, backup_name.clone()),
        env_plain(ENV_CLUSTER_NAME, cluster.name_any()),
        env_plain(ENV_CLUSTER_NAMESPACE, cluster_namespace),
        env_plain(ENV_CLUSTER_IMAGE, cluster_image),
        env_plain(
            ENV_BACKUP_INCLUDE_S3,
            if backup.spec.include_s3_artifacts {
                "1"
            } else {
                "0"
            },
        ),
        env_secret(
            ENV_DATABASE_URL,
            &cluster.spec.storage.postgres.url_secret_ref,
        ),
        env_secret(
            ENV_VAULT_MASTER_KEY,
            &cluster.spec.auth.vault_master_key_ref,
        ),
    ];
    push_source_s3_env(&mut env, &cluster.spec.storage.s3);
    push_backup_s3_env(&mut env, dest);
    env.push(env_plain(ENV_SCRATCH_DIR, SCRATCH_TMP_PATH));
    env.push(env_plain(ENV_TERMINATION_LOG_PATH, TERMINATION_LOG_PATH));

    let mut labels = common_labels(cluster, COMPONENT_BACKUP);
    labels.insert(
        "agistack.io/backup".to_string(),
        sanitize_k8s_label_value(&backup_name),
    );
    let annotations = BTreeMap::from([("agistack.io/backup-name".to_string(), backup_name)]);

    build_hardened_job(HardenedJobSpec {
        job_name,
        namespace: backup.namespace().or_else(|| cluster.namespace()),
        labels,
        annotations,
        owner_references: controller_owner_refs(backup),
        cluster,
        container_name: "backup",
        image: tools_image.trim(),
        args: vec!["backup-exec".to_string()],
        env,
        backoff_limit: 0,
        active_deadline_seconds: backup.spec.active_deadline_seconds,
    })
}

/// Build the `agistack-operator restore-exec [--validate-only]` Job for an `AgiStackRestore`.
pub fn build_restore_job(
    cluster: &AgiStackCluster,
    restore: &AgiStackRestore,
    dest: &S3BackupDestination,
    manifest_key: &str,
    tools_image: &str,
    validate_only: bool,
    job_name: &str,
) -> Job {
    let cluster_namespace = cluster.namespace().unwrap_or_else(|| "default".to_string());
    let restore_name = restore.name_any();

    let mut env = vec![
        env_plain(ENV_RESTORE_NAME, restore_name.clone()),
        env_plain(ENV_CLUSTER_NAME, cluster.name_any()),
        env_plain(ENV_CLUSTER_NAMESPACE, cluster_namespace),
        env_plain(ENV_RESTORE_MANIFEST_KEY, manifest_key.trim()),
        env_plain(
            ENV_RESTORE_S3_ARTIFACTS,
            if restore.spec.restore_s3_artifacts {
                "1"
            } else {
                "0"
            },
        ),
        env_plain(
            ENV_RESTORE_PURGE_S3_PREFIX,
            if restore.spec.purge_s3_prefix_before_restore {
                "1"
            } else {
                "0"
            },
        ),
        env_plain(
            ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH,
            if restore.spec.ignore_vault_key_mismatch {
                "1"
            } else {
                "0"
            },
        ),
        env_plain(
            ENV_RESTORE_VALIDATE_ONLY,
            if validate_only { "1" } else { "0" },
        ),
        env_secret(
            ENV_DATABASE_URL,
            &cluster.spec.storage.postgres.url_secret_ref,
        ),
        env_secret(
            ENV_VAULT_MASTER_KEY,
            &cluster.spec.auth.vault_master_key_ref,
        ),
    ];
    push_source_s3_env(&mut env, &cluster.spec.storage.s3);
    push_backup_s3_env(&mut env, dest);
    env.push(env_plain(ENV_SCRATCH_DIR, SCRATCH_TMP_PATH));
    env.push(env_plain(ENV_TERMINATION_LOG_PATH, TERMINATION_LOG_PATH));

    let component = if validate_only {
        COMPONENT_RESTORE_VALIDATE
    } else {
        COMPONENT_RESTORE
    };
    let mut labels = common_labels(cluster, component);
    labels.insert(
        "agistack.io/restore".to_string(),
        sanitize_k8s_label_value(&restore_name),
    );
    let annotations = BTreeMap::from([("agistack.io/restore-name".to_string(), restore_name)]);

    let mut args = vec!["restore-exec".to_string()];
    if validate_only {
        args.push("--validate-only".to_string());
    }

    build_hardened_job(HardenedJobSpec {
        job_name,
        namespace: restore.namespace().or_else(|| cluster.namespace()),
        labels,
        annotations,
        owner_references: controller_owner_refs(restore),
        cluster,
        container_name: if validate_only {
            "restore-validate"
        } else {
            "restore"
        },
        image: tools_image.trim(),
        args,
        env,
        backoff_limit: 0,
        active_deadline_seconds: restore.spec.active_deadline_seconds,
    })
}

fn push_backup_s3_env(env: &mut Vec<EnvVar>, dest: &S3BackupDestination) {
    env.push(env_plain(ENV_BACKUP_S3_BUCKET, dest.bucket.trim()));
    if let Some(endpoint) = trimmed_opt(dest.endpoint.as_deref()) {
        env.push(env_plain(ENV_BACKUP_S3_ENDPOINT, endpoint));
    }
    if let Some(region) = trimmed_opt(dest.region.as_deref()) {
        env.push(env_plain(ENV_BACKUP_S3_REGION, region));
    }
    if let Some(prefix) = trimmed_opt(dest.prefix.as_deref()) {
        env.push(env_plain(ENV_BACKUP_S3_PREFIX, prefix));
    }
    env.push(env_plain(
        ENV_BACKUP_S3_FORCE_PATH_STYLE,
        if dest.force_path_style {
            "true"
        } else {
            "false"
        },
    ));
    env.push(env_plain(
        ENV_BACKUP_S3_ENSURE_BUCKET,
        if dest.ensure_bucket { "true" } else { "false" },
    ));
    env.push(env_secret_key(
        ENV_BACKUP_S3_ACCESS_KEY,
        &dest.credentials_secret_ref.name,
        &dest.credentials_secret_ref.access_key_id_key,
    ));
    env.push(env_secret_key(
        ENV_BACKUP_S3_SECRET_KEY,
        &dest.credentials_secret_ref.name,
        &dest.credentials_secret_ref.secret_access_key_key,
    ));
    if let Some(session_key) = trimmed_opt(dest.credentials_secret_ref.session_token_key.as_deref())
    {
        env.push(env_secret_key(
            ENV_BACKUP_S3_SESSION_TOKEN,
            &dest.credentials_secret_ref.name,
            &session_key,
        ));
    }
}

struct HardenedJobSpec<'a> {
    job_name: &'a str,
    namespace: Option<String>,
    labels: BTreeMap<String, String>,
    annotations: BTreeMap<String, String>,
    owner_references: Option<Vec<OwnerReference>>,
    cluster: &'a AgiStackCluster,
    container_name: &'a str,
    image: &'a str,
    args: Vec<String>,
    env: Vec<EnvVar>,
    backoff_limit: i32,
    active_deadline_seconds: i64,
}

fn build_hardened_job(spec: HardenedJobSpec<'_>) -> Job {
    let node_selector = if spec.cluster.spec.pod.node_selector.is_empty() {
        None
    } else {
        Some(spec.cluster.spec.pod.node_selector.clone())
    };
    let tolerations = if spec.cluster.spec.pod.tolerations.is_empty() {
        None
    } else {
        Some(spec.cluster.spec.pod.tolerations.clone())
    };
    let annotations = if spec.annotations.is_empty() {
        None
    } else {
        Some(spec.annotations)
    };

    Job {
        metadata: ObjectMeta {
            name: Some(spec.job_name.to_string()),
            namespace: spec.namespace,
            labels: Some(spec.labels.clone()),
            annotations,
            owner_references: spec.owner_references,
            ..Default::default()
        },
        spec: Some(JobSpec {
            backoff_limit: Some(spec.backoff_limit),
            active_deadline_seconds: Some(spec.active_deadline_seconds),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(spec.labels),
                    ..Default::default()
                }),
                spec: Some(PodSpec {
                    restart_policy: Some("Never".to_string()),
                    service_account_name: trimmed_opt(
                        spec.cluster.spec.pod.service_account_name.as_deref(),
                    ),
                    image_pull_secrets: image_pull_secrets(spec.cluster),
                    security_context: Some(hardened_pod_security_context()),
                    node_selector,
                    tolerations,
                    containers: vec![Container {
                        name: spec.container_name.to_string(),
                        image: Some(spec.image.to_string()),
                        image_pull_policy: spec.cluster.spec.image.pull_policy.clone(),
                        args: Some(spec.args),
                        env: Some(spec.env),
                        security_context: Some(hardened_container_security_context()),
                        termination_message_path: Some(TERMINATION_LOG_PATH.to_string()),
                        termination_message_policy: Some("FallbackToLogsOnError".to_string()),
                        volume_mounts: Some(vec![VolumeMount {
                            name: VOLUME_TMP.to_string(),
                            mount_path: SCRATCH_TMP_PATH.to_string(),
                            ..Default::default()
                        }]),
                        ..Default::default()
                    }],
                    volumes: Some(vec![Volume {
                        name: VOLUME_TMP.to_string(),
                        empty_dir: Some(EmptyDirVolumeSource::default()),
                        ..Default::default()
                    }]),
                    ..Default::default()
                }),
            },
            ..Default::default()
        }),
        status: None,
    }
}
