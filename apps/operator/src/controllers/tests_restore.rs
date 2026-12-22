//! Reconciler state-machine tests for `AgiStackRestore` (validation-before-quiesce, full
//! quiesced restore lifecycle, overlapping S3 purge rejection, failed-restore safe quiesce,
//! preemption, `forceResumeToken`, and upgrade/restore mutual exclusion).

use crate::backup_exec::TerminationSummary;
use crate::crd::{
    AgiStackBackupStatus, BackupPhase, ClusterPhase, MaintenanceSpec, RestorePhase, UpgradePhase,
};

use super::fake_k8s::FakeK8sApiPort;
use super::tests::{
    boot_ready_cluster, sample_backup_cr, sample_backup_dest, sample_cluster, sample_restore_cr,
    t0, TEST_CLUSTER, TEST_NS,
};
use super::{reconcile_cluster, reconcile_restore, ControllerConfig, ReconcileDecision};

fn seed_succeeded_backup(api: &FakeK8sApiPort, name: &str) {
    let mut bk = sample_backup_cr(name, false);
    bk.spec.destination = Some(sample_backup_dest());
    bk.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some(format!("nightly/{name}/manifest.json")),
        postgres_dump_sha256: Some("a".repeat(64)),
        postgres_dump_bytes: Some(2048),
        s3_object_count: Some(5),
        vault_key_fingerprint: Some("b".repeat(64)),
        ..Default::default()
    });
    api.put_backup(bk);
}

fn restore_termination_json(op: &str, ok: bool, validate_only: bool, msg: &str) -> String {
    TerminationSummary {
        operation: op.to_string(),
        ok,
        backup_id: Some("bk-good".to_string()),
        manifest_key: Some("nightly/bk-good/manifest.json".to_string()),
        postgres_dump_sha256: Some("a".repeat(64)),
        postgres_dump_bytes: Some(2048),
        s3_object_count: Some(5),
        s3_purged_count: Some(0),
        vault_key_fingerprint: Some("b".repeat(64)),
        cluster_image: Some("ghcr.io/s1366560/agistack-host:v1.0.0".to_string()),
        validate_only: Some(validate_only),
        message: Some(msg.to_string()),
    }
    .to_compact_json()
    .expect("compact json")
}

#[tokio::test]
async fn restore_validation_failure_never_quiesces_cluster() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;
    seed_succeeded_backup(&api, "bk-bad");
    api.put_restore(sample_restore_cr("rs-bad", "bk-bad"));

    // 1. Pending -> Validating (creates --validate-only Job; maintenanceOwner remains None!)
    let r = api.restore(TEST_NS, "rs-bad").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock)
        .await
        .expect("enter validating");
    let r = api.restore(TEST_NS, "rs-bad").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Validating);
    let val_job = r
        .status
        .as_ref()
        .unwrap()
        .validation_job_name
        .clone()
        .expect("validation job created");
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner,
        None,
        "validation must not acquire maintenanceOwner or quiesce cluster"
    );

    // 2. Fail validation Job (e.g. vaultKeyFingerprint mismatch)
    api.mark_job_failed(
        TEST_NS,
        &val_job,
        "vault key mismatch",
        Some(restore_termination_json(
            "restore-validate",
            false,
            true,
            "vault key fingerprint mismatch",
        )),
    );
    let dec = reconcile_restore(&r, &api, &cfg, &clock)
        .await
        .expect("handle failed validation");
    assert_eq!(dec, ReconcileDecision::AwaitChange);

    let r = api.restore(TEST_NS, "rs-bad").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Failed);
    assert!(r
        .status
        .as_ref()
        .unwrap()
        .message
        .as_deref()
        .unwrap_or("")
        .contains("vault key fingerprint mismatch"));

    // Reconcile cluster and confirm it stayed running at 2 replicas with HPA intact!
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("cluster stays healthy");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.phase, ClusterPhase::Ready);
    assert_eq!(st.maintenance_owner, None);
    assert_eq!(st.ready_replicas, 2);
    assert_eq!(
        api.deployment(TEST_NS, TEST_CLUSTER)
            .unwrap()
            .spec
            .unwrap()
            .replicas,
        Some(2)
    );
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_some());
}

#[tokio::test]
async fn restore_full_lifecycle_quiesces_hpa_and_deployment_restores_migrates_and_resumes() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    // Configure cluster where S3 source bucket & prefix overlap a bad backup destination
    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.storage.s3.bucket = "shared-bucket".to_string();
    cluster.spec.storage.s3.key_prefix = Some("shared/data".to_string());
    boot_ready_cluster(&api, cluster, now).await;

    // 0. Review Focus #4: unsafe overlapping S3 purge MUST be rejected immediately before locking!
    let mut overlapping_bk = sample_backup_cr("bk-overlap", false);
    let mut bad_dest = sample_backup_dest();
    bad_dest.bucket = "shared-bucket".to_string();
    bad_dest.prefix = Some("shared".to_string());
    overlapping_bk.spec.destination = Some(bad_dest);
    overlapping_bk.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        manifest_key: Some("shared/bk-overlap/manifest.json".to_string()),
        ..Default::default()
    });
    api.put_backup(overlapping_bk);

    let mut unsafe_rs = sample_restore_cr("rs-unsafe-purge", "bk-overlap");
    unsafe_rs.spec.purge_s3_prefix_before_restore = true;
    api.put_restore(unsafe_rs);

    let r = api.restore(TEST_NS, "rs-unsafe-purge").unwrap();
    let dec = reconcile_restore(&r, &api, &cfg, &clock)
        .await
        .expect("reject unsafe purge cleanly");
    assert_eq!(dec, ReconcileDecision::AwaitChange);
    let r = api.restore(TEST_NS, "rs-unsafe-purge").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Failed);
    assert_eq!(r.status.as_ref().unwrap().validation_job_name, None);
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner,
        None,
        "rejected unsafe purge must never lock or quiesce cluster"
    );

    // Now test full safe restore lifecycle with disjoint backup bucket
    seed_succeeded_backup(&api, "bk-good");
    api.put_restore(sample_restore_cr("rs-good", "bk-good"));

    // 1. Pending -> Validating
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Validating);
    let val_job = r
        .status
        .as_ref()
        .unwrap()
        .validation_job_name
        .clone()
        .unwrap();

    // 2. Validating -> QuiescingCluster (acquires maintenanceOwner)
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(restore_termination_json(
            "restore-validate",
            true,
            true,
            "validated",
        )),
    );
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(
        r.status.as_ref().unwrap().phase,
        RestorePhase::QuiescingCluster
    );
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner
            .as_deref(),
        Some("rs-good")
    );

    // 3. Cluster reconciles maintenance -> deletes HPA and scales Deployment to 0!
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert!(
        api.hpa(TEST_NS, TEST_CLUSTER).is_none(),
        "HPA must be deleted while quiesced"
    );
    assert_eq!(
        api.deployment(TEST_NS, TEST_CLUSTER)
            .unwrap()
            .spec
            .unwrap()
            .replicas,
        Some(0),
        "Deployment replicas must be 0 while quiesced"
    );
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Maintenance
    );

    // While pods are still draining (ready_replicas = 1), restore MUST stay in QuiescingCluster!
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 1, 0, 1);
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-good")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::QuiescingCluster
    );

    // 4. Once pods drain to 0 -> QuiescingCluster -> Restoring (creates restore-exec Job)
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 0, 0, 0);
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Restoring);
    let restore_job = r
        .status
        .as_ref()
        .unwrap()
        .restore_job_name
        .clone()
        .expect("restore job created");

    // 5. Restoring -> PostRestoreMigrate (creates agistack-host migrate Job)
    api.mark_job_succeeded(
        TEST_NS,
        &restore_job,
        Some(restore_termination_json("restore", true, false, "restored")),
    );
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(
        r.status.as_ref().unwrap().phase,
        RestorePhase::PostRestoreMigrate
    );
    let mig_job = r
        .status
        .as_ref()
        .unwrap()
        .migration_job_name
        .clone()
        .expect("post-restore migration job created");

    // 6. PostRestoreMigrate -> ResumingCluster (releases maintenanceOwner)
    api.mark_job_succeeded(TEST_NS, &mig_job, None);
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(
        r.status.as_ref().unwrap().phase,
        RestorePhase::ResumingCluster
    );
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner,
        None,
        "ResumingCluster must release maintenanceOwner"
    );

    // 7. ResumingCluster -> Verifying
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Verifying);

    // 8. Cluster reconciles out of Maintenance -> recreates HPA & Deployment pods become ready
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_some());
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Ready
    );

    // 9. Verifying -> Succeeded!
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    let dec = reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(dec, ReconcileDecision::AwaitChange);
    let r = api.restore(TEST_NS, "rs-good").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Succeeded);
}

#[tokio::test]
async fn failed_restore_stays_quiesced_on_delete_and_allows_preemption_or_force_resume_token() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;
    seed_succeeded_backup(&api, "bk-good");
    api.put_restore(sample_restore_cr("rs-fail", "bk-good"));

    // Drive rs-fail into Restoring (quiescing cluster)
    let r = api.restore(TEST_NS, "rs-fail").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let val_job = api
        .restore(TEST_NS, "rs-fail")
        .unwrap()
        .status
        .unwrap()
        .validation_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(restore_termination_json(
            "restore-validate",
            true,
            true,
            "ok",
        )),
    );
    let r = api.restore(TEST_NS, "rs-fail").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 0, 0, 0);
    let r = api.restore(TEST_NS, "rs-fail").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let restore_job = api
        .restore(TEST_NS, "rs-fail")
        .unwrap()
        .status
        .unwrap()
        .restore_job_name
        .unwrap();

    // While rs-fail is actively Restoring, forceResumeToken MUST be blocked AND consumed so
    // leaving the stale token in spec.maintenance does NOT auto-unquiesce if rs-fail later fails!
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.maintenance = Some(MaintenanceSpec {
            paused: false,
            force_resume_token: Some("premature-token".to_string()),
        });
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let blocked_status = api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap();
    assert_eq!(
        blocked_status.maintenance_owner.as_deref(),
        Some("rs-fail"),
        "forceResumeToken must not clear lock while an active AgiStackRestore is running"
    );
    assert_eq!(
        blocked_status.acknowledged_resume_token.as_deref(),
        Some("premature-token"),
        "premature forceResumeToken must be consumed immediately so it cannot fire later"
    );

    // Leave premature-token UNTOUCHED in spec.maintenance and fail the restore Job!
    api.mark_job_failed(
        TEST_NS,
        &restore_job,
        "pg_restore aborted",
        Some(restore_termination_json(
            "restore",
            false,
            false,
            "pg_restore failed midway",
        )),
    );
    let r = api.restore(TEST_NS, "rs-fail").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-fail")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::Failed
    );

    // Delete the failed AgiStackRestore CR -> cluster MUST NOT auto-unquiesce!
    api.delete_restore(TEST_NS, "rs-fail");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(c.status.as_ref().unwrap().phase, ClusterPhase::Maintenance);
    assert_eq!(
        c.status.as_ref().unwrap().maintenance_owner.as_deref(),
        Some("rs-fail")
    );
    assert_eq!(
        api.deployment(TEST_NS, TEST_CLUSTER)
            .unwrap()
            .spec
            .unwrap()
            .replicas,
        Some(0)
    );
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_none());

    // Recovery Path A: A new AgiStackRestore CAN preempt the dead/failed owner lock!
    api.put_restore(sample_restore_cr("rs-retry", "bk-good"));
    let r2 = api.restore(TEST_NS, "rs-retry").unwrap();
    reconcile_restore(&r2, &api, &cfg, &clock)
        .await
        .expect("preemption allowed");
    let r2 = api.restore(TEST_NS, "rs-retry").unwrap();
    assert_eq!(r2.status.as_ref().unwrap().phase, RestorePhase::Validating);
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner
            .as_deref(),
        Some("rs-retry"),
        "new AgiStackRestore must take over maintenanceOwner from deleted/failed restore"
    );

    // Fail rs-retry validation too -> cluster stays safely quiesced under rs-retry!
    let val2 = r2
        .status
        .as_ref()
        .unwrap()
        .validation_job_name
        .clone()
        .unwrap();
    api.mark_job_failed(TEST_NS, &val2, "checksum failed", None);
    reconcile_restore(&r2, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-retry")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::Failed
    );
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner
            .as_deref(),
        Some("rs-retry")
    );

    // Recovery Path B: Operator manually repairs DB and sets spec.maintenance.forceResumeToken!
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.maintenance = Some(MaintenanceSpec {
            paused: false,
            force_resume_token: Some("manual-repair-2026-12-22".to_string()),
        });
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("forceResumeToken resumes cluster");

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.maintenance_owner, None);
    assert_eq!(
        st.acknowledged_resume_token.as_deref(),
        Some("manual-repair-2026-12-22")
    );
    assert!(
        api.hpa(TEST_NS, TEST_CLUSTER).is_some(),
        "HPA restored after forceResumeToken"
    );
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Ready
    );
}

#[tokio::test]
async fn restore_queues_behind_active_upgrade_and_upgrade_blocks_during_maintenance() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;
    seed_succeeded_backup(&api, "bk-good");

    // Part 1: Start an active upgrade on cluster (v1.0.0 -> v2.0.0)
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Migrating
    );

    // Create restore while upgrade is active -> MUST queue in Pending!
    api.put_restore(sample_restore_cr("rs-queued", "bk-good"));
    let r = api.restore(TEST_NS, "rs-queued").unwrap();
    let dec = reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert!(matches!(dec, ReconcileDecision::RequeueAfter(_)));
    let r = api.restore(TEST_NS, "rs-queued").unwrap();
    assert_eq!(r.status.as_ref().unwrap().phase, RestorePhase::Pending);
    assert_eq!(r.status.as_ref().unwrap().validation_job_name, None);
    assert!(r
        .status
        .as_ref()
        .unwrap()
        .conditions
        .iter()
        .any(|cond| cond.reason == "WaitingForUpgradeCompletion"));

    // Finish upgrade v2.0.0 -> cluster returns to Idle + Ready
    let mig_job = c
        .status
        .as_ref()
        .unwrap()
        .active_migration_job
        .clone()
        .unwrap();
    api.mark_job_succeeded(TEST_NS, &mig_job, None);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> RollingOut
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> Verifying
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // -> Idle
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Idle
    );

    // Now queued restore advances to Validating -> QuiescingCluster!
    let r = api.restore(TEST_NS, "rs-queued").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let val_job = api
        .restore(TEST_NS, "rs-queued")
        .unwrap()
        .status
        .unwrap()
        .validation_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(restore_termination_json(
            "restore-validate",
            true,
            true,
            "ok",
        )),
    );
    let r = api.restore(TEST_NS, "rs-queued").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .maintenance_owner
            .as_deref(),
        Some("rs-queued")
    );

    // Part 2: User edits spec.image to v3.0.0 WHILE cluster is in restore maintenance -> MUST NOT start upgrade!
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v3.0.0".to_string();
    });
    let jobs_before = api.all_jobs(TEST_NS).len();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.phase, ClusterPhase::Maintenance);
    assert_eq!(
        st.upgrade_phase,
        UpgradePhase::Idle,
        "upgrade MUST remain blocked during maintenance"
    );
    assert_eq!(
        api.all_jobs(TEST_NS).len(),
        jobs_before,
        "no migration Job may be created while cluster is quiesced for restore"
    );
    assert_eq!(
        api.deployment(TEST_NS, TEST_CLUSTER)
            .unwrap()
            .spec
            .unwrap()
            .replicas,
        Some(0)
    );
}

#[tokio::test]
async fn restore_completes_resume_and_verify_even_if_source_backup_cr_deleted_after_data_restore() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    boot_ready_cluster(&api, sample_cluster("v1.0.0"), now).await;
    seed_succeeded_backup(&api, "bk-ephemeral");
    api.put_restore(sample_restore_cr("rs-survive-gc", "bk-ephemeral"));

    // Drive through Validating -> QuiescingCluster -> Restoring -> PostRestoreMigrate
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let val_job = api
        .restore(TEST_NS, "rs-survive-gc")
        .unwrap()
        .status
        .unwrap()
        .validation_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &val_job,
        Some(restore_termination_json(
            "restore-validate",
            true,
            true,
            "ok",
        )),
    );
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 0, 0, 0);
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let restore_job = api
        .restore(TEST_NS, "rs-survive-gc")
        .unwrap()
        .status
        .unwrap()
        .restore_job_name
        .unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &restore_job,
        Some(restore_termination_json("restore", true, false, "ok")),
    );
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let mig_job = api
        .restore(TEST_NS, "rs-survive-gc")
        .unwrap()
        .status
        .unwrap()
        .migration_job_name
        .unwrap();

    // Source AgiStackBackup CR disappears (e.g. deleted or pruned) while in PostRestoreMigrate!
    api.remove_backup_immediately(TEST_NS, "bk-ephemeral");

    // Restore MUST still finish PostRestoreMigrate -> ResumingCluster -> Verifying -> Succeeded!
    api.mark_job_succeeded(TEST_NS, &mig_job, None);
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    assert_eq!(
        r.status.as_ref().unwrap().phase,
        RestorePhase::ResumingCluster
    );
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-survive-gc")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::Verifying
    );

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    let r = api.restore(TEST_NS, "rs-survive-gc").unwrap();
    reconcile_restore(&r, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.restore(TEST_NS, "rs-survive-gc")
            .unwrap()
            .status
            .unwrap()
            .phase,
        RestorePhase::Succeeded
    );
}
