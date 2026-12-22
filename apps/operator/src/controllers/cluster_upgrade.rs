//! Upgrade and initial-install state-machine phases for `AgiStackCluster`.

use chrono::{DateTime, Utc};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

use crate::builders::{
    build_deployment, build_migration_job, cluster_resource_name, common_labels,
    controller_owner_refs, sanitize_k8s_label_value, DeploymentBuildOpts, COMPONENT_BACKUP,
};
use crate::crd::{
    upsert_condition, AgiStackBackup, AgiStackBackupSpec, AgiStackCluster, AgiStackClusterStatus,
    BackupPhase, ClusterPhase, UpgradePhase,
};

use super::cluster::{
    apply_cluster_workloads, effective_desired_replicas, ClusterCtx, CONDITION_MAINTENANCE,
    CONDITION_READY, CONDITION_ROLLOUT_VERIFYING, CONDITION_UPGRADING, REQUEUE_DEGRADED,
    REQUEUE_FAST, REQUEUE_POLL, REQUEUE_STEADY_DRIFT,
};
use super::cluster_schedule::reconcile_scheduled_backups;
use super::{
    condition_at, is_job_failed, is_job_succeeded, job_failure_reason, make_k8s_name,
    parse_termination_summary, ControllerError, K8sEventSpec, ReconcileDecision,
    BACKUP_TRIGGER_LABEL, BACKUP_TRIGGER_PRE_UPGRADE, CLUSTER_REF_LABEL,
};

pub(crate) async fn reconcile_failed_upgrade(
    ctx: &ClusterCtx<'_>,
    mut status: AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let res_name = cluster_resource_name(ctx.cluster);
    if let Some(dep) = ctx.api.get_deployment(&ctx.ns, &res_name).await? {
        status.desired_replicas = effective_desired_replicas(ctx.cluster, Some(&dep), false);
        status.ready_replicas = dep
            .status
            .as_ref()
            .and_then(|s| s.ready_replicas)
            .unwrap_or(0);
    }
    status.phase = if status.current_image.is_some() {
        ClusterPhase::Degraded
    } else {
        ClusterPhase::Failed
    };
    ctx.api.update_cluster_status(ctx.cluster, status).await?;
    Ok(ReconcileDecision::AwaitChange)
}

pub(crate) async fn reconcile_pre_upgrade_backup(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<Option<ReconcileDecision>, ControllerError> {
    let effective_target = status
        .target_image
        .clone()
        .unwrap_or_else(|| ctx.target_image.clone());
    let backup_name = status.active_pre_upgrade_backup.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-pre-upgrade", ctx.name),
            &format!("pre-upgrade:{}:{effective_target}:{:?}", ctx.name, ctx.gen),
        )
    });

    if let Some(existing) = ctx.api.get_backup(&ctx.ns, &backup_name).await? {
        let phase = existing
            .status
            .as_ref()
            .map(|s| s.phase)
            .unwrap_or(BackupPhase::Pending);
        match phase {
            BackupPhase::Pending | BackupPhase::Running => {
                status.active_pre_upgrade_backup = Some(backup_name);
                return Ok(Some(ReconcileDecision::RequeueAfter(REQUEUE_POLL)));
            }
            BackupPhase::Succeeded => {
                ctx.api
                    .emit_event(
                        &ctx.obj_ref,
                        K8sEventSpec::normal(
                            "PreUpgradeBackupSucceeded",
                            "PreUpgradeBackup",
                            format!("Pre-upgrade backup '{backup_name}' succeeded"),
                        ),
                    )
                    .await?;
                status.active_pre_upgrade_backup = None;
                status.upgrade_phase = if ctx.cluster.spec.upgrade.run_migration_job {
                    UpgradePhase::Migrating
                } else {
                    UpgradePhase::RollingOut
                };
                return Ok(None);
            }
            BackupPhase::Failed => {
                let err_msg = existing
                    .status
                    .as_ref()
                    .and_then(|s| s.message.clone())
                    .unwrap_or_else(|| format!("Pre-upgrade backup '{backup_name}' failed"));
                status.upgrade_phase = UpgradePhase::Failed;
                status.phase = if status.current_image.is_some() {
                    ClusterPhase::Degraded
                } else {
                    ClusterPhase::Failed
                };
                upsert_condition(
                    &mut status.conditions,
                    condition_at(
                        CONDITION_UPGRADING,
                        "False",
                        "PreUpgradeBackupFailed",
                        &err_msg,
                        ctx.gen,
                        ctx.now,
                    ),
                );
                ctx.api
                    .emit_event(
                        &ctx.obj_ref,
                        K8sEventSpec::warning(
                            "PreUpgradeBackupFailed",
                            "PreUpgradeBackup",
                            err_msg,
                        ),
                    )
                    .await?;
                return Ok(Some(ReconcileDecision::AwaitChange));
            }
        }
    }

    let backup_cfg = ctx.cluster.spec.backup.as_ref().ok_or_else(|| {
        ControllerError::Validation(
            "spec.upgrade.backupBeforeUpgrade requires spec.backup to be configured".into(),
        )
    })?;
    let mut labels = common_labels(ctx.cluster, COMPONENT_BACKUP);
    labels.insert(
        BACKUP_TRIGGER_LABEL.to_string(),
        BACKUP_TRIGGER_PRE_UPGRADE.to_string(),
    );
    labels.insert(
        CLUSTER_REF_LABEL.to_string(),
        sanitize_k8s_label_value(&ctx.name),
    );

    let backup_cr = AgiStackBackup {
        metadata: ObjectMeta {
            name: Some(backup_name.clone()),
            namespace: Some(ctx.ns.clone()),
            labels: Some(labels),
            owner_references: controller_owner_refs(ctx.cluster),
            ..Default::default()
        },
        spec: AgiStackBackupSpec {
            cluster_ref: ctx.name.clone(),
            destination: Some(backup_cfg.destination.clone()),
            tools_image: backup_cfg.tools_image.clone(),
            include_s3_artifacts: backup_cfg.include_s3_artifacts,
            delete_remote_on_delete: false,
            active_deadline_seconds: 3600,
        },
        status: None,
    };
    ctx.api.create_backup(&ctx.ns, &backup_cr).await?;
    status.active_pre_upgrade_backup = Some(backup_name.clone());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "True",
            "PreUpgradeBackup",
            format!("Waiting for pre-upgrade backup '{backup_name}'"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "PreUpgradeBackupCreated",
                "PreUpgradeBackup",
                format!("Created pre-upgrade AgiStackBackup '{backup_name}'"),
            ),
        )
        .await?;
    Ok(Some(ReconcileDecision::RequeueAfter(REQUEUE_POLL)))
}

pub(crate) async fn reconcile_migrating(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let effective_target = status
        .target_image
        .clone()
        .unwrap_or_else(|| ctx.target_image.clone());
    status.phase = if status.current_image.is_some() {
        ClusterPhase::Upgrading
    } else {
        ClusterPhase::Provisioning
    };

    let job_name = status.active_migration_job.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-migrate", ctx.name),
            &format!("migrate:{}:{effective_target}:{:?}", ctx.name, ctx.gen),
        )
    });

    if let Some(job) = ctx.api.get_job(&ctx.ns, &job_name).await? {
        if is_job_succeeded(&job) {
            status.active_migration_job = None;
            status.upgrade_phase = UpgradePhase::RollingOut;
            upsert_condition(
                &mut status.conditions,
                condition_at(
                    CONDITION_UPGRADING,
                    "True",
                    "RollingOut",
                    format!("Migration job '{job_name}' succeeded; proceeding to rollout"),
                    ctx.gen,
                    ctx.now,
                ),
            );
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::normal(
                        "MigrationJobSucceeded",
                        "Migrate",
                        format!("Migration job '{job_name}' succeeded"),
                    ),
                )
                .await?;
            return Ok(ReconcileDecision::RequeueAfter(REQUEUE_FAST));
        }

        if is_job_failed(&job) {
            let term = ctx
                .api
                .get_job_termination_message(&ctx.ns, &job_name)
                .await?;
            let reason = parse_termination_summary(term.as_deref())
                .and_then(|s| s.message)
                .or_else(|| job_failure_reason(&job))
                .unwrap_or_else(|| format!("Migration job '{job_name}' failed"));
            status.upgrade_phase = UpgradePhase::Failed;
            status.phase = if status.current_image.is_some() {
                ClusterPhase::Degraded
            } else {
                ClusterPhase::Failed
            };
            upsert_condition(
                &mut status.conditions,
                condition_at(
                    CONDITION_UPGRADING,
                    "False",
                    "MigrationFailed",
                    &reason,
                    ctx.gen,
                    ctx.now,
                ),
            );
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::warning("MigrationJobFailed", "Migrate", reason),
                )
                .await?;
            return Ok(ReconcileDecision::AwaitChange);
        }

        status.active_migration_job = Some(job_name);
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    let job = build_migration_job(ctx.cluster, &effective_target, &job_name);
    ctx.api.create_job(&ctx.ns, &job).await?;
    status.active_migration_job = Some(job_name.clone());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "True",
            "Migrating",
            format!("Running schema migration job '{job_name}'"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "MigrationJobCreated",
                "Migrate",
                format!("Created migration Job '{job_name}' for image '{effective_target}'"),
            ),
        )
        .await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

pub(crate) async fn reconcile_rolling_out(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let effective_target = status
        .target_image
        .clone()
        .unwrap_or_else(|| ctx.target_image.clone());
    status.phase = if status.current_image.is_some() {
        ClusterPhase::Upgrading
    } else {
        ClusterPhase::Provisioning
    };

    let applied_dep = apply_cluster_workloads(ctx, Some(effective_target.clone())).await?;

    status.upgrade_phase = UpgradePhase::Verifying;
    status.desired_replicas = effective_desired_replicas(ctx.cluster, Some(&applied_dep), false);
    status.ready_replicas = applied_dep
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_ROLLOUT_VERIFYING,
            "True",
            "Verifying",
            format!("Verifying rollout of '{effective_target}'"),
            ctx.gen,
            ctx.now,
        ),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "True",
            "Verifying",
            format!("Deployment patched to '{effective_target}'; waiting for ready replicas"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "DeploymentRolledOut",
                "Rollout",
                format!("Applied Deployment with image '{effective_target}'"),
            ),
        )
        .await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

pub(crate) async fn reconcile_verifying(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let res_name = cluster_resource_name(ctx.cluster);
    let Some(dep) = ctx.api.get_deployment(&ctx.ns, &res_name).await? else {
        status.upgrade_phase = UpgradePhase::RollingOut;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_FAST));
    };

    let desired = effective_desired_replicas(ctx.cluster, Some(&dep), false);
    let dep_status = dep.status.as_ref();
    let total = dep_status.and_then(|s| s.replicas).unwrap_or(0);
    let updated = dep_status.and_then(|s| s.updated_replicas).unwrap_or(0);
    let ready = dep_status.and_then(|s| s.ready_replicas).unwrap_or(0);
    let available = dep_status.and_then(|s| s.available_replicas).unwrap_or(0);
    let unavailable = dep_status.and_then(|s| s.unavailable_replicas).unwrap_or(0);
    let gen_ok = match (
        dep.metadata.generation,
        dep_status.and_then(|s| s.observed_generation),
    ) {
        (Some(d_gen), Some(obs)) => obs >= d_gen,
        (Some(_), None) => false,
        (None, _) => true,
    };

    status.desired_replicas = desired;
    status.ready_replicas = ready;

    let rollout_complete = gen_ok
        && total <= updated
        && updated >= desired
        && ready >= desired
        && available >= desired
        && unavailable == 0;
    if rollout_complete {
        return complete_rollout_verification(ctx, status, ready, desired).await;
    }

    if is_rollout_deadline_exceeded(ctx.cluster, &dep, status, ctx.now) {
        return handle_rollout_deadline_exceeded(ctx, status, desired).await;
    }

    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

async fn complete_rollout_verification(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
    ready: i32,
    desired: i32,
) -> Result<ReconcileDecision, ControllerError> {
    let completed_image = status
        .target_image
        .clone()
        .unwrap_or_else(|| ctx.target_image.clone());
    let was_initial = status.current_image.is_none();
    status.current_image = Some(completed_image.clone());
    status.target_image = None;
    status.upgrade_phase = UpgradePhase::Idle;
    status.phase = ClusterPhase::Ready;
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_ROLLOUT_VERIFYING,
            "False",
            "Verified",
            "Rollout verified",
            ctx.gen,
            ctx.now,
        ),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "False",
            "Complete",
            format!("Cluster running '{completed_image}'"),
            ctx.gen,
            ctx.now,
        ),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "True",
            "ClusterReady",
            format!("{ready}/{desired} replicas ready"),
            ctx.gen,
            ctx.now,
        ),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_MAINTENANCE,
            "False",
            "Active",
            "Cluster is active",
            ctx.gen,
            ctx.now,
        ),
    );
    let (reason, msg) = if was_initial {
        (
            "ClusterReady",
            format!("Initial install complete with image '{completed_image}'"),
        )
    } else {
        (
            "UpgradeCompleted",
            format!("Upgrade complete with image '{completed_image}'"),
        )
    };
    ctx.api
        .emit_event(&ctx.obj_ref, K8sEventSpec::normal(reason, "Verify", msg))
        .await?;
    let next_wait = reconcile_scheduled_backups(ctx, status).await?;
    Ok(ReconcileDecision::RequeueAfter(
        next_wait
            .map(|d| d.clamp(REQUEUE_DEGRADED, REQUEUE_STEADY_DRIFT))
            .unwrap_or(REQUEUE_STEADY_DRIFT),
    ))
}

async fn handle_rollout_deadline_exceeded(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
    desired: i32,
) -> Result<ReconcileDecision, ControllerError> {
    status.upgrade_phase = UpgradePhase::Failed;
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_ROLLOUT_VERIFYING,
            "False",
            "DeadlineExceeded",
            "Rollout exceeded progressDeadlineSeconds",
            ctx.gen,
            ctx.now,
        ),
    );
    if ctx.cluster.spec.upgrade.auto_rollback_on_rollout_failure {
        if let Some(prev_image) = status.current_image.clone() {
            let rollback_dep = build_deployment(
                ctx.cluster,
                DeploymentBuildOpts {
                    image_override: Some(prev_image.clone()),
                    quiesced: false,
                    skip_auto_migrate: ctx.cluster.spec.upgrade.run_migration_job,
                },
            );
            ctx.api.apply_deployment(&ctx.ns, &rollback_dep).await?;
            status.phase = ClusterPhase::Degraded;
            let msg = format!(
                "Rollout exceeded progressDeadlineSeconds; rolled back Deployment to '{prev_image}'"
            );
            upsert_condition(
                &mut status.conditions,
                condition_at(
                    CONDITION_UPGRADING,
                    "False",
                    "RolledBack",
                    &msg,
                    ctx.gen,
                    ctx.now,
                ),
            );
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::warning("UpgradeRolledBack", "Rollback", msg),
                )
                .await?;
            return Ok(ReconcileDecision::AwaitChange);
        }
    }
    status.phase = if status.current_image.is_some() {
        ClusterPhase::Degraded
    } else {
        ClusterPhase::Failed
    };
    let msg = format!(
        "Rollout did not reach {desired} ready replicas within {}s",
        ctx.cluster.spec.upgrade.progress_deadline_seconds
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "False",
            "RolloutDeadlineExceeded",
            &msg,
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::warning("UpgradeRolloutTimedOut", "Verify", msg),
        )
        .await?;
    Ok(ReconcileDecision::AwaitChange)
}

fn is_rollout_deadline_exceeded(
    cluster: &AgiStackCluster,
    deployment: &Deployment,
    status: &AgiStackClusterStatus,
    now: DateTime<Utc>,
) -> bool {
    if let Some(conditions) = deployment
        .status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
    {
        if conditions.iter().any(|c| {
            c.type_ == "Progressing"
                && c.status == "False"
                && c.reason.as_deref() == Some("ProgressDeadlineExceeded")
        }) {
            return true;
        }
    }
    let Some(verify_cond) = status
        .conditions
        .iter()
        .find(|c| c.type_ == CONDITION_ROLLOUT_VERIFYING && c.status == "True")
    else {
        return false;
    };
    let Ok(started) = DateTime::parse_from_rfc3339(&verify_cond.last_transition_time) else {
        return false;
    };
    let elapsed = now.signed_duration_since(started.with_timezone(&Utc));
    elapsed.num_seconds() >= i64::from(cluster.spec.upgrade.progress_deadline_seconds)
}
