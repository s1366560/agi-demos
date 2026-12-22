//! Shared test fixtures and `AgiStackBackup` reconciler / finalizer cleanup tests.

use chrono::{DateTime, TimeZone, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

use crate::backup_exec::TerminationSummary;
use crate::crd::{
    AgiStackBackup, AgiStackBackupSpec, AgiStackCluster, AgiStackClusterSpec, AgiStackRestore,
    AgiStackRestoreSpec, AuthSpec, AutoscalingSpec, BackupPhase, BackupRetentionSpec,
    ClusterBackupSpec, ClusterPhase, ImageSpec, IngressSpec, MonitoringSpec, NetworkPolicySpec,
    PdbSpec, PluginsSpec, PodSpecOverrides, PostgresStorageSpec, S3BackupDestination,
    S3CredentialsSecretRef, S3StorageSpec, SandboxSpec, SecretKeyRef, StorageSpec, UpgradePhase,
    UpgradeSpec, BACKUP_CLEANUP_FINALIZER,
};

use super::fake_k8s::FakeK8sApiPort;
use super::{
    reconcile_backup, reconcile_cluster, ControllerConfig, ReconcileDecision,
    DEFAULT_BACKUP_TOOLS_IMAGE,
};

pub const TEST_NS: &str = "agistack-test";
pub const TEST_CLUSTER: &str = "prod-agi";

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 0, 0, 0).unwrap()
}

pub fn sample_backup_dest() -> S3BackupDestination {
    S3BackupDestination {
        bucket: "agistack-backups".to_string(),
        endpoint: Some("http://minio.storage.svc:9000".to_string()),
        region: Some("us-east-1".to_string()),
        prefix: Some("nightly".to_string()),
        force_path_style: true,
        ensure_bucket: false,
        credentials_secret_ref: S3CredentialsSecretRef {
            name: "backup-s3-creds".to_string(),
            access_key_id_key: "accessKeyId".to_string(),
            secret_access_key_key: "secretAccessKey".to_string(),
            session_token_key: None,
        },
    }
}

pub fn sample_cluster(tag: &str) -> AgiStackCluster {
    AgiStackCluster {
        metadata: ObjectMeta {
            name: Some(TEST_CLUSTER.to_string()),
            namespace: Some(TEST_NS.to_string()),
            uid: Some("uid-cluster-prod-agi".to_string()),
            generation: Some(1),
            ..Default::default()
        },
        spec: AgiStackClusterSpec {
            image: ImageSpec {
                repository: "ghcr.io/s1366560/agistack-host".to_string(),
                tag: tag.to_string(),
                digest: None,
                pull_policy: Some("IfNotPresent".to_string()),
                pull_secrets: Vec::new(),
            },
            replicas: 2,
            auth: AuthSpec {
                secret_key_ref: SecretKeyRef {
                    name: "agi-auth".to_string(),
                    key: "secretKey".to_string(),
                },
                vault_master_key_ref: SecretKeyRef {
                    name: "agi-auth".to_string(),
                    key: "vaultMasterKey".to_string(),
                },
                bootstrap_admin: None,
                cors_origins: vec!["https://agi.example.com".to_string()],
            },
            storage: StorageSpec {
                postgres: PostgresStorageSpec {
                    url_secret_ref: SecretKeyRef {
                        name: "agi-pg".to_string(),
                        key: "databaseUrl".to_string(),
                    },
                    project_id: None,
                    max_connections: Some(20),
                    lease_pool_connections: Some(4),
                    statement_timeout_ms: Some(30_000),
                },
                s3: S3StorageSpec {
                    bucket: "agistack-data".to_string(),
                    endpoint: Some("http://minio.storage.svc:9000".to_string()),
                    region: Some("us-east-1".to_string()),
                    key_prefix: Some("prod-data".to_string()),
                    force_path_style: true,
                    ensure_bucket: false,
                    credentials_secret_ref: S3CredentialsSecretRef {
                        name: "source-s3-creds".to_string(),
                        access_key_id_key: "accessKeyId".to_string(),
                        secret_access_key_key: "secretAccessKey".to_string(),
                        session_token_key: None,
                    },
                },
                neo4j: None,
            },
            llm: None,
            plugins: PluginsSpec::default(),
            sandbox: SandboxSpec::default(),
            autoscaling: AutoscalingSpec::default(),
            upgrade: UpgradeSpec::default(),
            backup: Some(ClusterBackupSpec {
                destination: sample_backup_dest(),
                tools_image: Some("ghcr.io/s1366560/agistack-backup:v1".to_string()),
                schedule: None,
                include_s3_artifacts: true,
                retention: BackupRetentionSpec::default(),
            }),
            maintenance: None,
            ingress: Some(IngressSpec {
                enabled: true,
                class_name: Some("nginx".to_string()),
                hosts: vec!["agi.example.com".to_string()],
                tls: Vec::new(),
                annotations: Default::default(),
            }),
            pdb: Some(PdbSpec::default()),
            network_policy: NetworkPolicySpec::default(),
            monitoring: MonitoringSpec::default(),
            pod: PodSpecOverrides::default(),
        },
        status: None,
    }
}

pub fn sample_backup_cr(name: &str, delete_remote: bool) -> AgiStackBackup {
    AgiStackBackup {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(TEST_NS.to_string()),
            uid: Some(format!("uid-backup-{name}")),
            generation: Some(1),
            ..Default::default()
        },
        spec: AgiStackBackupSpec {
            cluster_ref: TEST_CLUSTER.to_string(),
            destination: None,
            tools_image: None,
            include_s3_artifacts: true,
            delete_remote_on_delete: delete_remote,
            active_deadline_seconds: 3600,
        },
        status: None,
    }
}

pub fn sample_restore_cr(name: &str, backup_ref: &str) -> AgiStackRestore {
    AgiStackRestore {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(TEST_NS.to_string()),
            uid: Some(format!("uid-restore-{name}")),
            generation: Some(1),
            ..Default::default()
        },
        spec: AgiStackRestoreSpec {
            cluster_ref: TEST_CLUSTER.to_string(),
            backup_ref: Some(backup_ref.to_string()),
            external_source: None,
            restore_s3_artifacts: true,
            purge_s3_prefix_before_restore: false,
            ignore_vault_key_mismatch: false,
            suspend_cluster_during_restore: true,
            run_post_restore_migration: true,
            tools_image: None,
            active_deadline_seconds: 3600,
        },
        status: None,
    }
}

pub fn sample_backup_termination_json(backup_name: &str) -> String {
    TerminationSummary {
        operation: "backup".to_string(),
        ok: true,
        backup_id: Some(backup_name.to_string()),
        manifest_key: Some(format!("nightly/{backup_name}/manifest.json")),
        postgres_dump_sha256: Some("a".repeat(64)),
        postgres_dump_bytes: Some(4096),
        s3_object_count: Some(12),
        s3_purged_count: None,
        vault_key_fingerprint: Some("b".repeat(64)),
        cluster_image: Some("ghcr.io/s1366560/agistack-host:v1.0.0".to_string()),
        validate_only: None,
        message: Some("backup completed".to_string()),
    }
    .to_compact_json()
    .expect("compact json")
}

/// Drive a fresh `AgiStackCluster` through initial migration, rollout, and readiness so tests
/// start from a clean steady-state `Ready` cluster with HPA + 2 ready replicas.
pub async fn boot_ready_cluster(
    api: &FakeK8sApiPort,
    cluster: AgiStackCluster,
    now: DateTime<Utc>,
) -> AgiStackCluster {
    let cfg = ControllerConfig::default();
    let clock = || now;
    api.put_cluster(cluster);

    // 1. Idle -> Migrating (creates migration Job)
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, api, &cfg, &clock)
        .await
        .expect("reconcile 1");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let mig_job = c
        .status
        .as_ref()
        .and_then(|s| s.active_migration_job.clone())
        .expect("migration job created");
    api.mark_job_succeeded(TEST_NS, &mig_job, None);

    // 2. Migrating -> RollingOut
    reconcile_cluster(&c, api, &cfg, &clock)
        .await
        .expect("reconcile 2");

    // 3. RollingOut -> Verifying (applies Deployment/Service/HPA/PDB/Ingress)
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, api, &cfg, &clock)
        .await
        .expect("reconcile 3");

    // Simulate HPA scaling Deployment to 2 and pods becoming Ready
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);

    // 4. Verifying -> Idle (Ready)
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, api, &cfg, &clock)
        .await
        .expect("reconcile 4");

    let ready = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = ready.status.as_ref().expect("status populated");
    assert_eq!(st.phase, ClusterPhase::Ready);
    assert_eq!(st.upgrade_phase, UpgradePhase::Idle);
    assert_eq!(st.ready_replicas, 2);
    ready
}

#[tokio::test]
async fn backup_lifecycle_parses_termination_summary_and_finalizer_cleans_remote_s3() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig {
        default_backup_tools_image: DEFAULT_BACKUP_TOOLS_IMAGE.to_string(),
    };
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;

    // 1. Create backup with deleteRemoteOnDelete = true
    let bk = api.put_backup(sample_backup_cr("bk-001", true));
    let dec = reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("reconcile backup start");
    assert!(matches!(dec, ReconcileDecision::RequeueAfter(_)));

    let bk = api.backup(TEST_NS, "bk-001").expect("backup exists");
    assert!(
        bk.metadata
            .finalizers
            .as_deref()
            .unwrap_or_default()
            .contains(&BACKUP_CLEANUP_FINALIZER.to_string()),
        "backup must attach s3-cleanup finalizer"
    );
    let st = bk.status.as_ref().expect("backup status");
    assert_eq!(st.phase, BackupPhase::Running);
    let job_name = st.job_name.clone().expect("backup job created");
    assert!(api.job(TEST_NS, &job_name).is_some());

    // 2. Job succeeds with TerminationSummary JSON
    api.mark_job_succeeded(
        TEST_NS,
        &job_name,
        Some(sample_backup_termination_json("bk-001")),
    );
    let dec = reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("reconcile backup succeeded");
    assert_eq!(dec, ReconcileDecision::AwaitChange);

    let bk = api.backup(TEST_NS, "bk-001").expect("backup exists");
    let st = bk.status.as_ref().expect("backup status");
    assert_eq!(st.phase, BackupPhase::Succeeded);
    assert_eq!(
        st.manifest_key.as_deref(),
        Some("nightly/bk-001/manifest.json")
    );
    assert_eq!(st.postgres_dump_bytes, Some(4096));
    assert_eq!(st.s3_object_count, Some(12));
    assert_eq!(
        st.vault_key_fingerprint.as_deref(),
        Some("b".repeat(64).as_str())
    );

    // 3. Delete backup while remote S3 cleanup fails -> finalizer MUST remain!
    api.mark_backup_deleting(TEST_NS, "bk-001", now);
    api.set_remote_cleanup_error(Some("transient S3 timeout".to_string()));
    let bk = api
        .backup(TEST_NS, "bk-001")
        .expect("backup still terminating");
    let err = reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect_err("transient S3 failure must error so controller retries");
    assert!(err.to_string().contains("transient S3 timeout"));
    let still_there = api
        .backup(TEST_NS, "bk-001")
        .expect("finalizer must keep backup until remote cleanup succeeds");
    assert!(still_there
        .metadata
        .finalizers
        .as_deref()
        .unwrap_or_default()
        .contains(&BACKUP_CLEANUP_FINALIZER.to_string()));

    // 4. Remote cleanup recovers -> cleans prefix and removes finalizer (object deleted)
    api.set_remote_cleanup_error(None);
    let dec = reconcile_backup(&still_there, &api, &cfg, &clock)
        .await
        .expect("remote cleanup succeeds");
    assert_eq!(dec, ReconcileDecision::AwaitChange);
    assert!(
        api.backup(TEST_NS, "bk-001").is_none(),
        "backup removed after finalizer cleared"
    );
    let cleanups = api.remote_cleanups();
    assert_eq!(cleanups.len(), 1);
    assert_eq!(cleanups[0].prefix, "nightly/bk-001");
    assert_eq!(cleanups[0].destination.bucket, "agistack-backups");

    // 5. Backup with deleteRemoteOnDelete = false MUST NOT delete remote objects on CR deletion
    let bk2 = api.put_backup(sample_backup_cr("bk-keep", false));
    reconcile_backup(&bk2, &api, &cfg, &clock)
        .await
        .expect("start bk-keep");
    assert!(api.backup(TEST_NS, "bk-keep").is_some());
    api.mark_backup_deleting(TEST_NS, "bk-keep", now);
    let bk2 = api.backup(TEST_NS, "bk-keep").expect("bk-keep terminating");
    reconcile_backup(&bk2, &api, &cfg, &clock)
        .await
        .expect("finalize bk-keep without S3 delete");
    assert!(api.backup(TEST_NS, "bk-keep").is_none());
    assert_eq!(
        api.remote_cleanups().len(),
        1,
        "deleteRemoteOnDelete=false must not invoke remote S3 cleanup"
    );
}

#[tokio::test]
async fn backup_rejects_recursive_self_backup_and_helpers_enforce_safety_bounds() {
    use super::make_k8s_name;
    use super::remote_cleaner::validate_remote_cleanup_prefix;

    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    // Configure cluster whose source S3 bucket overlaps backup destination prefix
    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.storage.s3.bucket = "shared-bucket".to_string();
    cluster.spec.storage.s3.key_prefix = Some("app".to_string());
    boot_ready_cluster(&api, cluster, now).await;

    let mut bad_dest = sample_backup_dest();
    bad_dest.bucket = "shared-bucket".to_string();
    bad_dest.prefix = Some("app/backups".to_string());

    let mut bk = sample_backup_cr("bk-recursive", true);
    bk.spec.destination = Some(bad_dest);
    let bk = api.put_backup(bk);
    let dec = reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("recursive self-backup fails cleanly");
    assert_eq!(dec, ReconcileDecision::AwaitChange);

    let bk = api.backup(TEST_NS, "bk-recursive").unwrap();
    let st = bk.status.as_ref().unwrap();
    assert_eq!(st.phase, BackupPhase::Failed);
    assert_eq!(st.job_name, None);

    // Deleting an unstarted failed backup with deleteRemoteOnDelete=true must remove finalizer cleanly
    api.mark_backup_deleting(TEST_NS, "bk-recursive", now);
    let bk = api.backup(TEST_NS, "bk-recursive").unwrap();
    reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("unstarted backup deletion removes finalizer cleanly");
    assert!(api.backup(TEST_NS, "bk-recursive").is_none());
    assert!(
        api.remote_cleanups().is_empty(),
        "unstarted failed backup must not invoke remote S3 deletion"
    );

    // Remote cleanup prefix guard rejects empty, traversal, and escaping prefixes
    let dest = sample_backup_dest();
    assert!(validate_remote_cleanup_prefix(&dest, "").is_err());
    assert!(validate_remote_cleanup_prefix(&dest, "../escape").is_err());
    assert!(validate_remote_cleanup_prefix(&dest, "other-prefix/bk1").is_err());
    assert_eq!(
        validate_remote_cleanup_prefix(&dest, "nightly/bk1").unwrap(),
        "nightly/bk1"
    );

    // RFC 1123 name helper bounds long names strictly to <= 63 lowercase chars
    let long_name = make_k8s_name(
        &format!("Very_Long_Cluster_Name_{}", "a".repeat(80)),
        "seed-v2",
    );
    assert!(long_name.len() <= 63);
    assert!(long_name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    assert!(!long_name.starts_with('-') && !long_name.ends_with('-'));
}
