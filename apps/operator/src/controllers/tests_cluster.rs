//! Reconciler state-machine tests for `AgiStackCluster` (initial install, upgrade, rollback,
//! cron scheduled backups, and retention GC).

use std::sync::{Arc, Mutex};

use chrono::Duration as ChronoDuration;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::ResourceExt;

use crate::crd::{BackupPhase, BackupRetentionSpec, ClusterPhase, UpgradePhase};

use super::fake_k8s::FakeK8sApiPort;
use super::tests::{
    boot_ready_cluster, sample_backup_termination_json, sample_cluster, t0, TEST_CLUSTER, TEST_NS,
};
use super::{
    reconcile_backup, reconcile_cluster, ControllerConfig, ReconcileDecision, BACKUP_TRIGGER_LABEL,
    BACKUP_TRIGGER_SCHEDULED,
};

fn deployment_host_image(dep: &k8s_openapi::api::apps::v1::Deployment) -> Option<String> {
    dep.spec
        .as_ref()?
        .template
        .spec
        .as_ref()?
        .containers
        .first()?
        .image
        .clone()
}

#[tokio::test]
async fn cluster_initial_install_migrates_deploys_and_becomes_ready() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    api.put_cluster(sample_cluster("v1.0.0"));

    // Step 1: Initial install runs Migration Job BEFORE creating Deployment/Service/HPA/PDB/Ingress
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let dec = reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("step 1");
    assert!(matches!(dec, ReconcileDecision::RequeueAfter(_)));

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().expect("status");
    assert_eq!(st.phase, ClusterPhase::Provisioning);
    assert_eq!(st.upgrade_phase, UpgradePhase::Migrating);
    assert_eq!(st.current_image, None);
    assert_eq!(
        st.target_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );
    let mig_job = st
        .active_migration_job
        .clone()
        .expect("active_migration_job set");
    assert!(api.job(TEST_NS, &mig_job).is_some());
    assert!(
        api.deployment(TEST_NS, TEST_CLUSTER).is_none(),
        "Deployment must not be applied before initial migration succeeds"
    );

    // Step 2: Migration Job succeeds -> Migrating -> RollingOut
    api.mark_job_succeeded(TEST_NS, &mig_job, None);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("step 2");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::RollingOut
    );

    // Step 3: RollingOut applies Deployment (with replicas omitted for HPA), Service, HPA, PDB, Ingress -> Verifying
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("step 3");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Verifying
    );
    assert!(api.deployment(TEST_NS, TEST_CLUSTER).is_some());
    assert!(api.service(TEST_NS, TEST_CLUSTER).is_some());
    assert!(api.hpa(TEST_NS, TEST_CLUSTER).is_some());
    assert!(api.pdb(TEST_NS, TEST_CLUSTER).is_some());
    assert!(api.ingress(TEST_NS, TEST_CLUSTER).is_some());

    let applied = api.applied_deployments();
    assert_eq!(applied.len(), 1);
    assert_eq!(
        applied[0].spec.as_ref().unwrap().replicas,
        None,
        "SSA Deployment patch must omit spec.replicas when HPA is enabled and not quiesced"
    );
    assert_eq!(
        deployment_host_image(&applied[0]).as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );

    // Step 4: While pods are not yet ready, stay in Verifying
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 1, 1);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("step 4 waiting");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Verifying
    );

    // Step 5: Once updated & ready replicas meet desired, cluster transitions to Ready + Idle
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("step 5 ready");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.phase, ClusterPhase::Ready);
    assert_eq!(st.upgrade_phase, UpgradePhase::Idle);
    assert_eq!(
        st.current_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );
    assert_eq!(st.target_image, None);
    assert_eq!(st.ready_replicas, 2);
    assert_eq!(st.desired_replicas, 2);
}

#[tokio::test]
async fn cluster_upgrade_runs_pre_backup_then_migrate_then_rollout_and_preserves_old_deployment_on_migrate_failure(
) {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let now = t0();
    let clock = || now;

    let mut initial = sample_cluster("v1.0.0");
    initial.spec.upgrade.backup_before_upgrade = true;
    boot_ready_cluster(&api, initial, now).await;

    let deploy_count_before_upgrade = api.applied_deployments().len();

    // Trigger upgrade to v2.0.0 (which will fail migration)
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0".to_string();
    });

    // 1. Idle -> PreUpgradeBackup (creates owned AgiStackBackup CR; Deployment untouched)
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("start pre-upgrade backup");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.phase, ClusterPhase::Upgrading);
    assert_eq!(st.upgrade_phase, UpgradePhase::PreUpgradeBackup);
    let pre_bk_name = st
        .active_pre_upgrade_backup
        .clone()
        .expect("pre-upgrade backup CR created");
    assert_eq!(api.applied_deployments().len(), deploy_count_before_upgrade);

    // Run backup controller to succeed the pre-upgrade backup
    let bk = api
        .backup(TEST_NS, &pre_bk_name)
        .expect("pre-upgrade backup");
    reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("start backup job");
    let bk = api.backup(TEST_NS, &pre_bk_name).unwrap();
    let bk_job = bk.status.as_ref().unwrap().job_name.clone().unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &bk_job,
        Some(sample_backup_termination_json(&pre_bk_name)),
    );
    reconcile_backup(&bk, &api, &cfg, &clock)
        .await
        .expect("complete backup");
    assert_eq!(
        api.backup(TEST_NS, &pre_bk_name)
            .unwrap()
            .status
            .unwrap()
            .phase,
        BackupPhase::Succeeded
    );

    // 2. PreUpgradeBackup -> Migrating (creates v2.0.0 migration Job; Deployment still untouched)
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("enter migrating");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.upgrade_phase, UpgradePhase::Migrating);
    let mig_job_v2 = st.active_migration_job.clone().expect("v2 migration job");
    assert_eq!(api.applied_deployments().len(), deploy_count_before_upgrade);

    // 3. Fail v2.0.0 migration Job -> upgradePhase = Failed, running Deployment UNTOUCHED!
    api.mark_job_failed(TEST_NS, &mig_job_v2, "migration SQL syntax error", None);
    let dec = reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("handle failed migration");
    assert_eq!(dec, ReconcileDecision::AwaitChange);

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.upgrade_phase, UpgradePhase::Failed);
    assert_eq!(
        st.current_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );
    assert_eq!(
        api.applied_deployments().len(),
        deploy_count_before_upgrade,
        "failed migration MUST NOT patch the running Deployment"
    );
    assert_eq!(
        deployment_host_image(&api.deployment(TEST_NS, TEST_CLUSTER).unwrap()).as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0")
    );

    // 4. Recovery: update spec.image to v2.0.1 -> resets Failed and runs full upgrade cleanly!
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.1".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock)
        .await
        .expect("restart upgrade for v2.0.1");
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::PreUpgradeBackup
    );
    let pre_bk_2 = c
        .status
        .as_ref()
        .unwrap()
        .active_pre_upgrade_backup
        .clone()
        .unwrap();
    assert_ne!(pre_bk_2, pre_bk_name);

    // Complete second pre-upgrade backup
    let bk2 = api.backup(TEST_NS, &pre_bk_2).unwrap();
    reconcile_backup(&bk2, &api, &cfg, &clock).await.unwrap();
    let bk2 = api.backup(TEST_NS, &pre_bk_2).unwrap();
    let bk2_job = bk2.status.as_ref().unwrap().job_name.clone().unwrap();
    api.mark_job_succeeded(
        TEST_NS,
        &bk2_job,
        Some(sample_backup_termination_json(&pre_bk_2)),
    );
    reconcile_backup(&bk2, &api, &cfg, &clock).await.unwrap();

    // PreUpgradeBackup -> Migrating
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Migrating
    );
    let mig_job_v201 = c
        .status
        .as_ref()
        .unwrap()
        .active_migration_job
        .clone()
        .unwrap();
    assert_ne!(mig_job_v201, mig_job_v2);

    // Migrating -> RollingOut
    api.mark_job_succeeded(TEST_NS, &mig_job_v201, None);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::RollingOut
    );

    // RollingOut -> Verifying (Deployment now patched to v2.0.1!)
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Verifying
    );
    assert_eq!(
        deployment_host_image(&api.deployment(TEST_NS, TEST_CLUSTER).unwrap()).as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v2.0.1")
    );

    // Verifying -> Idle (Ready at v2.0.1!)
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    let st = c.status.as_ref().unwrap();
    assert_eq!(st.phase, ClusterPhase::Ready);
    assert_eq!(st.upgrade_phase, UpgradePhase::Idle);
    assert_eq!(
        st.current_image.as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v2.0.1")
    );
}

#[tokio::test]
async fn cluster_scheduled_backup_fires_on_cron_and_prunes_by_retention() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let current_time = Arc::new(Mutex::new(t0()));
    let clock = || *current_time.lock().unwrap();

    let mut cluster = sample_cluster("v1.0.0");
    cluster.metadata.creation_timestamp = Some(Time(
        k8s_openapi::jiff::Timestamp::from_second(t0().timestamp()).unwrap(),
    ));
    let backup_cfg = cluster.spec.backup.as_mut().unwrap();
    backup_cfg.schedule = Some("0 * * * *".to_string()); // hourly on the hour
    backup_cfg.retention = BackupRetentionSpec {
        max_backups: 2,
        max_age_days: None,
    };

    boot_ready_cluster(&api, cluster, t0()).await;

    let mut created_names = Vec::new();
    for hour in 1..=4 {
        let tick = t0() + ChronoDuration::hours(hour);
        *current_time.lock().unwrap() = tick;

        let c = api.cluster(TEST_NS, TEST_CLUSTER);
        reconcile_cluster(&c, &api, &cfg, &clock)
            .await
            .expect("scheduled backup tick");

        let scheduled: Vec<_> = api
            .all_backups(TEST_NS)
            .into_iter()
            .filter(|b| {
                b.metadata
                    .labels
                    .as_ref()
                    .and_then(|l| l.get(BACKUP_TRIGGER_LABEL))
                    .map(String::as_str)
                    == Some(BACKUP_TRIGGER_SCHEDULED)
                    && b.metadata.deletion_timestamp.is_none()
            })
            .collect();

        let newest = scheduled
            .iter()
            .find(|b| !created_names.contains(&b.name_any()))
            .cloned()
            .expect("new scheduled AgiStackBackup CR created for cron tick");

        assert!(
            newest.spec.delete_remote_on_delete,
            "scheduled backups MUST set deleteRemoteOnDelete = true"
        );
        assert!(
            newest
                .metadata
                .owner_references
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|o| o.name == TEST_CLUSTER),
            "scheduled backup must be owned by AgiStackCluster"
        );
        created_names.push(newest.name_any());

        // Complete the newly spawned backup CR through backup reconciler
        reconcile_backup(&newest, &api, &cfg, &clock)
            .await
            .expect("start scheduled backup job");
        let bk = api.backup(TEST_NS, &newest.name_any()).unwrap();
        let job_name = bk.status.as_ref().unwrap().job_name.clone().unwrap();
        api.mark_job_succeeded(
            TEST_NS,
            &job_name,
            Some(sample_backup_termination_json(&newest.name_any())),
        );
        reconcile_backup(&bk, &api, &cfg, &clock)
            .await
            .expect("finish scheduled backup");

        // Reconcile cluster again so retention GC prunes completed backups > maxBackups (2)
        let c = api.cluster(TEST_NS, TEST_CLUSTER);
        reconcile_cluster(&c, &api, &cfg, &clock)
            .await
            .expect("retention GC reconcile");

        // Finalize any backups marked for deletion by retention GC
        for b in api.all_backups(TEST_NS) {
            if b.metadata.deletion_timestamp.is_some() {
                reconcile_backup(&b, &api, &cfg, &clock)
                    .await
                    .expect("finalize pruned backup");
            }
        }
    }

    assert_eq!(created_names.len(), 4);
    let remaining: Vec<String> = api
        .all_backups(TEST_NS)
        .into_iter()
        .map(|b| b.name_any())
        .collect();
    assert_eq!(
        remaining.len(),
        2,
        "retention.maxBackups=2 must retain only the 2 newest completed backups"
    );
    assert!(remaining.contains(&created_names[2]));
    assert!(remaining.contains(&created_names[3]));
    assert_eq!(
        api.remote_cleanups().len(),
        2,
        "pruned scheduled backups must delete their remote S3 objects via finalizer"
    );
}

#[tokio::test]
async fn cluster_rollout_deadline_exceeded_triggers_auto_rollback() {
    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let current_time = Arc::new(Mutex::new(t0()));
    let clock = || *current_time.lock().unwrap();

    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.upgrade.run_migration_job = false;
    cluster.spec.upgrade.progress_deadline_seconds = 60;
    cluster.spec.upgrade.auto_rollback_on_rollout_failure = true;
    api.put_cluster(cluster);

    // Boot v1.0.0 without migration job
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap(); // Idle -> RollingOut -> Verifying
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

    // Upgrade to broken v2.0.0 image
    api.update_cluster_spec(TEST_NS, TEST_CLUSTER, |c| {
        c.spec.image.tag = "v2.0.0-broken".to_string();
    });
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }
    assert_eq!(
        deployment_host_image(&api.deployment(TEST_NS, TEST_CLUSTER).unwrap()).as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v2.0.0-broken")
    );

    // Pods fail to become ready and progressDeadlineSeconds (60s) elapses
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 1, 0);
    *current_time.lock().unwrap() = t0() + ChronoDuration::seconds(65);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    assert_eq!(
        c.status.as_ref().unwrap().upgrade_phase,
        UpgradePhase::Failed
    );
    assert_eq!(
        deployment_host_image(&api.deployment(TEST_NS, TEST_CLUSTER).unwrap()).as_deref(),
        Some("ghcr.io/s1366560/agistack-host:v1.0.0"),
        "autoRollbackOnRolloutFailure=true must patch Deployment back to previous currentImage"
    );
}

#[tokio::test]
async fn cluster_retention_prunes_by_max_age_preserves_adhoc_and_verifying_guards_stale_generation()
{
    use super::tests::sample_backup_cr;
    use crate::crd::AgiStackBackupStatus;

    let api = FakeK8sApiPort::new();
    let cfg = ControllerConfig::default();
    let current_time = Arc::new(Mutex::new(t0()));
    let clock = || *current_time.lock().unwrap();

    let mut cluster = sample_cluster("v1.0.0");
    cluster.spec.upgrade.run_migration_job = false;
    cluster.spec.backup.as_mut().unwrap().retention = BackupRetentionSpec {
        max_backups: 10,
        max_age_days: Some(3),
    };
    api.put_cluster(cluster);

    // Initial rollout to Verifying
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    if c.status.as_ref().unwrap().upgrade_phase == UpgradePhase::RollingOut {
        reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    }

    // Stale observedGeneration (< Deployment metadata.generation) MUST NOT mark Verifying complete!
    api.set_deployment_hpa_replicas(TEST_NS, TEST_CLUSTER, 2);
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    api.set_deployment_observed_generation(TEST_NS, TEST_CLUSTER, 0);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER)
            .status
            .unwrap()
            .upgrade_phase,
        UpgradePhase::Verifying,
        "stale Deployment observedGeneration must not prematurely complete Verifying"
    );

    // Matching observedGeneration completes Verifying -> Ready
    api.set_deployment_status(TEST_NS, TEST_CLUSTER, 2, 2, 2);
    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();
    assert_eq!(
        api.cluster(TEST_NS, TEST_CLUSTER).status.unwrap().phase,
        ClusterPhase::Ready
    );

    // Seed an old ad-hoc backup (no scheduled label) AND an old owned scheduled backup
    let old_ts = (t0() - ChronoDuration::days(5)).to_rfc3339();
    let mut adhoc = sample_backup_cr("bk-adhoc-old", false);
    adhoc.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        completed_at: Some(old_ts.clone()),
        ..Default::default()
    });
    api.put_backup(adhoc);

    let mut old_sched = sample_backup_cr("bk-sched-old", true);
    old_sched.metadata.labels = Some(std::collections::BTreeMap::from([(
        BACKUP_TRIGGER_LABEL.to_string(),
        BACKUP_TRIGGER_SCHEDULED.to_string(),
    )]));
    old_sched.metadata.owner_references =
        api.cluster(TEST_NS, TEST_CLUSTER).metadata.uid.map(|uid| {
            vec![
                k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference {
                    api_version: "agistack.io/v1alpha1".to_string(),
                    kind: "AgiStackCluster".to_string(),
                    name: TEST_CLUSTER.to_string(),
                    uid,
                    controller: Some(true),
                    block_owner_deletion: Some(true),
                },
            ]
        });
    old_sched.status = Some(AgiStackBackupStatus {
        phase: BackupPhase::Succeeded,
        completed_at: Some(old_ts),
        ..Default::default()
    });
    api.put_backup(old_sched);

    let c = api.cluster(TEST_NS, TEST_CLUSTER);
    reconcile_cluster(&c, &api, &cfg, &clock).await.unwrap();

    assert!(
        api.backup(TEST_NS, "bk-sched-old").is_none(),
        "scheduled backup older than maxAgeDays must be pruned"
    );
    assert!(
        api.backup(TEST_NS, "bk-adhoc-old").is_some(),
        "ad-hoc user backup must NEVER be pruned by scheduled retention GC"
    );
}
