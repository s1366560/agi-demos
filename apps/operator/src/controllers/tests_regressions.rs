//! Regression tests covering Round 1 review findings across Cluster, Backup, and Restore
//! reconcilers (maxSurge rollout verification, remote cleanup prefix guard, pause-during-verifying,
//! non-suspended restore mutual exclusion, mid-restore backup deletion, and cross-cluster backupRef).

use std::sync::{Arc, Mutex};

use chrono::Duration as ChronoDuration;
use k8s_openapi::api::apps::v1::DeploymentStatus;

use crate::backup_exec::TerminationSummary;
use crate::builders::{ENV_BACKUP_S3_BUCKET, ENV_BACKUP_S3_PREFIX};
use crate::crd::{
    AgiStackBackupStatus, BackupPhase, ClusterPhase, MaintenanceSpec, RestorePhase, UpgradePhase,
    BACKUP_CLEANUP_FINALIZER,
};

use super::fake_k8s::FakeK8sApiPort;
use super::remote_cleaner::validate_remote_cleanup_prefix;
use super::tests::{
    boot_ready_cluster, sample_backup_cr, sample_backup_dest, sample_cluster, sample_restore_cr,
    t0, TEST_CLUSTER, TEST_NS,
};
use super::{reconcile_backup, reconcile_cluster, reconcile_restore, ControllerConfig};

fn term_json(op: &str, ok: bool, validate_only: bool) -> String {
    TerminationSummary {
        operation: op.to_string(),
        ok,
        backup_id: Some("bk-1".to_string()),
        manifest_key: Some("nightly/bk-1/manifest.json".to_string()),
        postgres_dump_sha256: Some("a".repeat(64)),
        postgres_dump_bytes: Some(1024),
        s3_object_count: Some(2),
        s3_purged_count: Some(0),
        vault_key_fingerprint: Some("b".repeat(64)),
        cluster_image: Some("ghcr.io/s1366560/agistack-host:v1.0.0".to_string()),
        validate_only: Some(validate_only),
        message: Some("ok".to_string()),
    }
    .to_compact_json()
    .expect("compact json")
}

fn job_env_value(job: &k8s_openapi::api::batch::v1::Job, var: &str) -> Option<String> {
    job.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .containers
        .first()?
        .env
        .as_ref()?
        .iter()
        .find(|e| e.name == var)
        .and_then(|e| e.value.clone())
}

#[tokio::test]
async fn max_surge_broken_image_rollout_does_not_prematurely_succeed_and_rejects_none_observed_generation(
) {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let current_time = Arc::new(Mutex::new(t0()));
    let clock = || *current_time.lock().unwrap();

    // Single-replica non-HPA cluster so maxSurge=1 broken rollout has replicas=2, updated=1, ready=1, unavailable=1
    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.autoscaling.enabled = false;
    cluster.spec.replicas = 1;
    cluster.spec.upgrade.run_migration_job = false;
    cluster.spec.upgrade.progress_deadline_seconds = 60;
    api.put_cluster(cluster);

    // Boot v1.0.0 -> RollingOut -> Verifying
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }

    // 1. observedGeneration == None while metadata.generation == Some(1) MUST NOT pass Verifying!
    api.set_deployment_raw_status(
        TEST_NS,
        TEST_CLUSTER,
        DeploymentStatus {
            observed_generation: None,
            replicas: Some(1),
            updated_replicas: Some(1),
            ready_replicas: Some(1),
            available_replicas: Some(1),
            unavailable_replicas: Some(0),
            ..Default::default()
        },
    );
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Verifying,
        "observedGeneration=None must not mark Verifying complete"
    );

    // Complete v1.0.0 install cleanly
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 1, 1, 1);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Ready
    );

    // 2. Upgrade to broken v2.0.0 with RollingUpdate maxUnavailable=0, maxSurge=1
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0-bad".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }

    // Exact Kubernetes DeploymentStatus during maxSurge=1 broken-image rollout:
    // 1 old pod Ready/Available + 1 new broken surge pod Unavailable -> total=2, updated=1, ready=1, unavailable=1
    let dep_gen = api
        .deployment(TEST_NS, TEST_CLUSTER)
        .unwrap()
        .metadata
        .generation;
    api.set_deployment_raw_status(
        TEST_NS,
        TEST_CLUSTER,
        DeploymentStatus {
            observed_generation: dep_gen,
            replicas: Some(2),
            updated_replicas: Some(1),
            ready_replicas: Some(1),
            available_replicas: Some(1),
            unavailable_replicas: Some(1),
            ..Default::default()
        },
    );
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let st = api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap();
    assert_eq!(
        st.upgrade_phase,
        UpgradePhase::Verifying,
        "broken maxSurge=1 rollout with old ready pod must stay in Verifying, never falsely succeed"
    );
    assert_eq!(
        st.current_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );

    // Deadline expiry transitions cleanly to UpgradePhase::Failed
    *current_time.lock().unwrap() = t0() + ChronoDuration::seconds(65);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Failed
    );
}

#[tokio::test]
async fn remote_cleanup_prefix_rejects_dest_prefix_root_and_malformed_manifest_key() {
    let dest = sample_backup_dest(); // prefix = Some("nightly")

    // Exact match with dest.prefix MUST be rejected so cleanup can never wipe all backups!
    assert!(
        validate_remote_cleanup_prefix(&dest, "nightly").is_err(),
        "backup_prefix equal to dest.prefix must be rejected"
    );
    assert!(
        validate_remote_cleanup_prefix(&dest, "nightly/").is_err(),
        "backup_prefix equal to dest.prefix/ must be rejected"
    );
    assert!(
        validate_remote_cleanup_prefix(&dest, "nightly-sibling/bk-1").is_err(),
        "sibling prefix without '/' boundary must be rejected"
    );
    assert_eq!(
        validate_remote_cleanup_prefix(&dest, "nightly/bk-1").unwrap(),
        "nightly/bk-1"
    );

    // Tampered manifest_key = "nightly/manifest.json" (parent == dest.prefix) MUST fall back
    // safely to "nightly/<backup-name>" instead of deleting all of "nightly/"!
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;
    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;

    let mut bk = sample_backup_cr("bk-tampered", true);
    bk.metadata.finalizers = Some(vec![BACKUP_CLEANUP_FINALIZER.to_string()]);
    bk.spec.destination = Some(dest);
    bk.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        job_name: Some("backup-bk-tampered".to_string()),
        manifest_key: Some("nightly/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(bk);
    api.mark_backup_deleting(TEST_NS, "bk-tampered", now);

    let bk = api.backup(TEST_NS, "bk-tampered").unwrap();
    reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("deletion falls back safely to backup root prefix");
    let cleanups = api.remote_cleanups();
    assert_eq!(cleanups.len(), 1);
    assert_eq!(
        cleanups[0].prefix, "nightly/bk-tampered",
        "must never delete dest.prefix root 'nightly'"
    );
}

#[tokio::test]
async fn manual_pause_during_verifying_rewinds_to_rolling_out_and_resumes_cleanly() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let current_time = Arc::new(Mutex::new(t0()));
    let clock = || *current_time.lock().unwrap();

    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.upgrade.run_migration_job = false;
    cluster.spec.upgrade.progress_deadline_seconds = 60;
    api.put_cluster(cluster);

    // Initial install -> Ready at v1.0.0
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Ready
    );

    // Start upgrade to v2.0.0 -> reaches Verifying
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Verifying
    );

    // Pause manually mid-Verifying!
    *current_time.lock().unwrap() = t0() + ChronoDuration::seconds(10);
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.maintenance = Some(MaintenanceSpec {
            paused: true,
            force_resume_token: None,
        });
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let paused_st = api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap();
    assert_eq!(paused_st.phase, ClusterPhase::Maintenance);
    assert_eq!(
        paused_st.upgrade_phase,
        UpgradePhase::RollingOut,
        "pausing during Verifying must rewind to RollingOut so unpause re-applies workloads"
    );
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_none());
    assert_eq!(
        api.deployment(TEST_NS, TEST_CLUSTER)
            .unwrap()
            .spec
            .unwrap()
            .replicas,
        Some(0)
    );

    // Advance clock well beyond original progressDeadlineSeconds while paused, then unpause!
    *current_time.lock().unwrap() = t0() + ChronoDuration::seconds(500);
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.maintenance = Some(MaintenanceSpec {
            paused: false,
            force_resume_token: None,
        });
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    // Unpause re-applied Deployment + HPA and entered Verifying with a FRESH deadline!
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Verifying
    );
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_some());

    // Simulate pods starting up 10s later -> still within fresh deadline, completes cleanly!
    *current_time.lock().unwrap() = t0() + ChronoDuration::seconds(510);
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    let final_st = api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap();
    assert_eq!(final_st.phase, ClusterPhase::Ready);
    assert_eq!(final_st.upgrade_phase, UpgradePhase::Idle);
    assert_eq!(
        final_st.current_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v2.0.0")
    );
}

#[tokio::test]
async fn non_suspended_restore_waits_for_active_upgrade_and_active_restore_before_starting_job() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;

    let mut bk = sample_backup_cr("bk-1", false);
    bk.spec.destination = Some(sample_backup_dest());
    bk.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some("nightly/bk-1/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(bk);

    let mut rs = sample_restore_cr("rs-nosuspend", "bk-1");
    rs.spec.suspend_cluster_during_restore = false;
    api.put_restore(rs);

    // Pending -> Validating
    let r = api.restore(TEST_NS, "rs-nosuspend").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let val_job = api
        .restore(TEST_NS, "rs-nosuspend")
        .unwrap()
        .status
        .unwrap()
        .validation_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(term_json("restore-validate", true, true)),
    );

    // An upgrade starts while rs-nosuspend was validating!
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Migrating
    );

    // Reconcile rs-nosuspend twice -> MUST wait in Validating without creating restore Job or
    // emitting ValidationSucceeded repeatedly!
    for _ in 0..2 {
        let r = api.restore(TEST_NS, "rs-nosuspend").unwrap();
        reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
        let st = api
            .restore(TEST_NS, "rs-nosuspend")
            .unwrap()
            .status
            .unwrap();
        assert_eq!(st.phase, RestorePhase::Validating);
        assert_eq!(st.restore_job_name, None);
    }
    assert_eq!(
        api.events()
            .iter()
            .filter(|e| e.event.reason == "ValidationSucceeded")
            .count(),
        0,
        "ValidationSucceeded must not fire repeatedly while queued behind active upgrade"
    );

    // Complete upgrade -> cluster returns to Idle
    let mig_job = api
        .cluster(TEST_NS, TEST_CLUSTER)
        .status
        .unwrap()
        .active_migration_job
        .unwrap();
    api.mark_job_succeeded(TEST_NS, &mig_job, None);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> RollingOut
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> Verifying
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> Idle

    // Also verify rs-nosuspend waits if another active restore acquires maintenanceOwner!
    let mut active_other = sample_restore_cr("rs-active-other", "bk-1");
    active_other.status = Some(crate::crd::AgiStackRestoreStatus {
        phase: RestorePhase::Restoring,
        ..Default::default()
    });
    api.put_restore(active_other);
    let mut c_with_owner = api.cluster(TEST_NS, TEST_CLUSTER);
    let mut st_with_owner = c_with_owner.status.clone().unwrap();
    st_with_owner.maintenance_owner = Some("rs-active-other".to_string());
    c_with_owner.status = Some(st_with_owner);
    api.put_cluster(c_with_owner);

    let r = api.restore(TEST_NS, "rs-nosuspend").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let st = api
        .restore(TEST_NS, "rs-nosuspend")
        .unwrap()
        .status
        .unwrap();
    assert_eq!(st.phase, RestorePhase::Validating);
    assert_eq!(st.restore_job_name, None);
    assert!(st
        .conditions
        .iter()
        .any(|cond| cond.reason == "WaitingForActiveRestore"));

    // Release active restore lock -> rs-nosuspend now emits ValidationSucceeded ONCE and enters Restoring!
    let mut c_clear = api.cluster(TEST_NS, TEST_CLUSTER);
    c_clear.status.as_mut().unwrap().maintenance_owner = None;
    api.put_cluster(c_clear);

    let r = api.restore(TEST_NS, "rs-nosuspend").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let st = api
        .restore(TEST_NS, "rs-nosuspend")
        .unwrap()
        .status
        .unwrap();
    assert_eq!(st.phase, RestorePhase::Restoring);
    assert!(st.restore_job_name.is_some());
    assert_eq!(
        api.events()
            .iter()
            .filter(|e| e.event.reason == "ValidationSucceeded")
            .count(),
        1
    );
}

#[tokio::test]
async fn deleting_source_backup_cr_during_restoring_does_not_abort_running_restore_job() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;

    let mut bk = sample_backup_cr("bk-mid-delete", false);
    bk.spec.destination = Some(sample_backup_dest());
    bk.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some("nightly/bk-mid-delete/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(bk);
    api.put_restore(sample_restore_cr("rs-mid-delete", "bk-mid-delete"));

    // Drive to Restoring so restore-exec Job is created and running
    let r = api.restore(TEST_NS, "rs-mid-delete").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let val_job = api
        .restore(TEST_NS, "rs-mid-delete")
        .unwrap()
        .status
        .unwrap()
        .validation_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(term_json("restore-validate", true, true)),
    );
    let r = api.restore(TEST_NS, "rs-mid-delete").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 0, 0, 0);
    let r = api.restore(TEST_NS, "rs-mid-delete").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let restore_job = api
        .restore(TEST_NS, "rs-mid-delete")
        .unwrap()
        .status
        .unwrap()
        .restore_job_name
        .unwrap();

    // Delete the source AgiStackBackup CR WHILE restore-exec Job is actively running!
    api.remove_backup_immediately(TEST_NS, "bk-mid-delete");

    // Reconcile while Job is still running -> must stay Restoring cleanly (never BackupNotFound)!
    let r = api.restore(TEST_NS, "rs-mid-delete").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-mid-delete")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::Restoring
    );

    // Job succeeds -> advances smoothly to PostRestoreMigrate!
    api.mark_job_succeeded(
        TEST_NS,
        &restore_job,
        Some(term_json("restore", true, false)),
    );
    let r = api.restore(TEST_NS, "rs-mid-delete").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-mid-delete")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::PostRestoreMigrate
    );
}

#[tokio::test]
async fn cross_cluster_backup_ref_resolves_destination_from_source_cluster() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    // Source cluster A uses bucket "bucket-cluster-a", prefix "from-a"
    let mut cluster_a = sample_cluster("v1.0.0");
    cluster_a.metadata.name = Some("cluster-a".to_string());
    cluster_a.metadata.uid = Some("uid-cluster-a".to_string());
    let dest_a = &mut cluster_a.spec.backup.as_mut().unwrap().destination;
    dest_a.bucket = "bucket-cluster-a".to_string();
    dest_a.prefix = Some("from-a".to_string());
    api.put_cluster(cluster_a);

    // Target cluster B uses bucket "bucket-cluster-b", prefix "from-b"
    let mut cluster_b = sample_cluster("v1.0.0");
    cluster_b.metadata.name = Some("cluster-b".to_string());
    cluster_b.metadata.uid = Some("uid-cluster-b".to_string());
    let dest_b = &mut cluster_b.spec.backup.as_mut().unwrap().destination;
    dest_b.bucket = "bucket-cluster-b".to_string();
    dest_b.prefix = Some("from-b".to_string());
    api.put_cluster(cluster_b);

    // Ad-hoc backup taken from cluster-a with spec.destination = None (inherits cluster-a)
    let mut bk_a = sample_backup_cr("bk-from-a", false);
    bk_a.spec.cluster_ref = "cluster-a".to_string();
    bk_a.spec.destination = None;
    bk_a.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some("from-a/bk-from-a/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(bk_a);

    // Restore bk-from-a into cluster-b -> MUST resolve cluster-a's destination!
    let mut rs_b = sample_restore_cr("rs-into-b", "bk-from-a");
    rs_b.spec.cluster_ref = "cluster-b".to_string();
    api.put_restore(rs_b);

    let r = api.restore(TEST_NS, "rs-into-b").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let st = api.restore(TEST_NS, "rs-into-b").unwrap().status.unwrap();
    assert_eq!(st.phase, RestorePhase::Validating);
    let val_job_name = st.validation_job_name.expect("validation job created");
    let val_job = api.job(TEST_NS, &val_job_name).expect("job exists");
    assert_eq!(
        job_env_value(&val_job, ENV_BACKUP_S3_BUCKET).as_deref(),
        Some("bucket-cluster-a"),
        "cross-cluster backupRef must use source cluster's backup bucket, not target cluster-b's"
    );
    assert_eq!(
        job_env_value(&val_job, ENV_BACKUP_S3_PREFIX).as_deref(),
        Some("from-a")
    );

    // If source cluster does not exist, must fail BackupDestinationMissing rather than silently
    // reading target cluster-b's backup destination!
    let mut bk_orphan = sample_backup_cr("bk-from-deleted", false);
    bk_orphan.spec.cluster_ref = "cluster-deleted".to_string();
    bk_orphan.spec.destination = None;
    bk_orphan.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some("from-b/bk-from-deleted/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(bk_orphan);

    let mut rs_orphan = sample_restore_cr("rs-orphan", "bk-from-deleted");
    rs_orphan.spec.cluster_ref = "cluster-b".to_string();
    api.put_restore(rs_orphan);

    let r = api.restore(TEST_NS, "rs-orphan").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let st = api.restore(TEST_NS, "rs-orphan").unwrap().status.unwrap();
    assert_eq!(st.phase, RestorePhase::Failed);
    assert!(st
        .conditions
        .iter()
        .any(|c| c.reason == "BackupDestinationMissing"));
    assert_eq!(st.validation_job_name, None);
}
