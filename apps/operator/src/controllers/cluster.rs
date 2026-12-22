//! Reconciler state machine for `AgiStackCluster`.
//!
//! Coordinates maintenance/quiesce and `forceResumeToken` recovery, Server-Side Apply steady-state
//! workload reconciliation, controlled upgrades (`cluster_upgrade`), and scheduled backups /
//! retention GC (`cluster_schedule`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::ObjectReference;
use kube::{Resource, ResourceExt};

use crate::builders::{
    build_deployment, build_hpa, build_ingress, build_network_policy, build_pdb, build_service,
    build_service_monitor, cluster_resource_name, DeploymentBuildOpts,
};
use crate::crd::{
    upsert_condition, AgiStackCluster, AgiStackClusterStatus, ClusterPhase, UpgradePhase,
};

use super::cluster_schedule::reconcile_scheduled_backups;
use super::cluster_upgrade::{
    reconcile_failed_upgrade, reconcile_migrating, reconcile_pre_upgrade_backup,
    reconcile_rolling_out, reconcile_verifying,
};
use super::{
    condition_at, is_restore_active, ControllerConfig, ControllerError, K8sApiPort, K8sEventSpec,
    ReconcileDecision,
};

pub(crate) const REQUEUE_FAST: Duration = Duration::from_secs(1);
pub(crate) const REQUEUE_POLL: Duration = Duration::from_secs(5);
pub(crate) const REQUEUE_DEGRADED: Duration = Duration::from_secs(10);
pub(crate) const REQUEUE_MAINTENANCE_IDLE: Duration = Duration::from_secs(30);
pub(crate) const REQUEUE_STEADY_DRIFT: Duration = Duration::from_secs(300);

pub(crate) const CONDITION_READY: &str = "Ready";
pub(crate) const CONDITION_UPGRADING: &str = "Upgrading";
pub(crate) const CONDITION_MAINTENANCE: &str = "Maintenance";
pub(crate) const CONDITION_ROLLOUT_VERIFYING: &str = "RolloutVerifying";

pub(crate) struct ClusterCtx<'a> {
    pub(crate) cluster: &'a AgiStackCluster,
    pub(crate) api: &'a dyn K8sApiPort,
    pub(crate) ns: String,
    pub(crate) name: String,
    pub(crate) gen: Option<i64>,
    pub(crate) obj_ref: ObjectReference,
    pub(crate) target_image: String,
    pub(crate) now: DateTime<Utc>,
}

/// Reconcile an `AgiStackCluster` CR.
pub async fn reconcile_cluster(
    cluster: &AgiStackCluster,
    api: &dyn K8sApiPort,
    _config: &ControllerConfig,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
) -> Result<ReconcileDecision, ControllerError> {
    if cluster.metadata.deletion_timestamp.is_some() {
        return Ok(ReconcileDecision::AwaitChange);
    }

    let ctx = ClusterCtx {
        cluster,
        api,
        ns: cluster.namespace().unwrap_or_else(|| "default".to_string()),
        name: cluster.name_any(),
        gen: cluster.metadata.generation,
        obj_ref: cluster.object_ref(&()),
        target_image: cluster.spec.image.resolved_image(),
        now: clock(),
    };
    let mut status = cluster.status.clone().unwrap_or_default();
    status.observed_generation = ctx.gen;

    if let Err(err) = cluster.spec.validate() {
        status.phase = ClusterPhase::Failed;
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "False",
                "InvalidSpec",
                &err,
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::warning("InvalidSpec", "ValidateSpec", err),
            )
            .await?;
        ctx.api.update_cluster_status(cluster, status).await?;
        return Ok(ReconcileDecision::AwaitChange);
    }

    // 1. Evaluate explicit forceResumeToken recovery (Review Focus #2).
    // Never auto-unquiesce a deleted/failed restore without an explicit token or preemption.
    evaluate_force_resume_token(&ctx, &mut status).await?;

    // 2. Maintenance / quiesce path: delete HPA, force Deployment replicas=0, block upgrades.
    let manual_paused = cluster.spec.maintenance.as_ref().is_some_and(|m| m.paused);
    if manual_paused || status.maintenance_owner.is_some() {
        return reconcile_quiesced(&ctx, manual_paused, status).await;
    }

    // 3. Recovery from UpgradePhase::Failed when user updates spec.image away from failed target.
    if status.upgrade_phase == UpgradePhase::Failed {
        if status.target_image.as_deref() != Some(ctx.target_image.as_str()) {
            status.upgrade_phase = UpgradePhase::Idle;
            status.active_migration_job = None;
            status.active_pre_upgrade_backup = None;
            status.target_image = None;
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::normal(
                        "UpgradeReset",
                        "ResetUpgrade",
                        format!(
                            "Target image changed to '{}'; resetting failed upgrade",
                            ctx.target_image
                        ),
                    ),
                )
                .await?;
        } else {
            return reconcile_failed_upgrade(&ctx, status).await;
        }
    }

    // 4. Kick off initial install or upgrade from Idle when target image differs from current.
    if status.upgrade_phase == UpgradePhase::Idle
        && status.current_image.as_deref() != Some(ctx.target_image.as_str())
    {
        status.target_image = Some(ctx.target_image.clone());
        if status.current_image.is_none() {
            status.phase = ClusterPhase::Provisioning;
            status.upgrade_phase = if cluster.spec.upgrade.run_migration_job {
                UpgradePhase::Migrating
            } else {
                UpgradePhase::RollingOut
            };
        } else {
            status.phase = ClusterPhase::Upgrading;
            status.upgrade_phase =
                if cluster.spec.upgrade.backup_before_upgrade && cluster.spec.backup.is_some() {
                    UpgradePhase::PreUpgradeBackup
                } else if cluster.spec.upgrade.run_migration_job {
                    UpgradePhase::Migrating
                } else {
                    UpgradePhase::RollingOut
                };
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::normal(
                        "UpgradeStarted",
                        "StartUpgrade",
                        format!(
                            "Starting upgrade from '{}' to '{}'",
                            status.current_image.as_deref().unwrap_or("none"),
                            ctx.target_image
                        ),
                    ),
                )
                .await?;
        }
    }

    // 5. Execute active upgrade phase or steady-state reconciliation.
    if status.upgrade_phase == UpgradePhase::PreUpgradeBackup {
        if let Some(decision) = reconcile_pre_upgrade_backup(&ctx, &mut status).await? {
            ctx.api.update_cluster_status(cluster, status).await?;
            return Ok(decision);
        }
    }

    let decision = match status.upgrade_phase {
        UpgradePhase::Migrating => reconcile_migrating(&ctx, &mut status).await?,
        UpgradePhase::RollingOut => reconcile_rolling_out(&ctx, &mut status).await?,
        UpgradePhase::Verifying => reconcile_verifying(&ctx, &mut status).await?,
        UpgradePhase::Idle => reconcile_steady_state(&ctx, &mut status).await?,
        UpgradePhase::PreUpgradeBackup | UpgradePhase::Failed => ReconcileDecision::AwaitChange,
    };
    ctx.api.update_cluster_status(cluster, status).await?;
    Ok(decision)
}

async fn evaluate_force_resume_token(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<(), ControllerError> {
    let Some(token) = ctx
        .cluster
        .spec
        .maintenance
        .as_ref()
        .and_then(|m| m.force_resume_token.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Ok(());
    };
    let Some(owner_name) = status.maintenance_owner.clone() else {
        return Ok(());
    };
    if status.acknowledged_resume_token.as_deref() == Some(token) {
        return Ok(());
    }

    if let Some(owner_restore) = ctx.api.get_restore(&ctx.ns, &owner_name).await? {
        if is_restore_active(&owner_restore) {
            // Consume the premature token so if the active restore later fails, the stale token
            // cannot automatically unquiesce the cluster against a half-restored database.
            status.acknowledged_resume_token = Some(token.to_string());
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::warning(
                        "ForceResumeBlocked",
                        "ForceResume",
                        format!(
                            "Consumed and ignored premature forceResumeToken while AgiStackRestore '{owner_name}' is actively running; set a new token after failure to resume"
                        ),
                    ),
                )
                .await?;
            return Ok(());
        }
    }

    status.maintenance_owner = None;
    status.acknowledged_resume_token = Some(token.to_string());
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "MaintenanceForceResumed",
                "ForceResume",
                format!("Cleared maintenance lock '{owner_name}' via forceResumeToken"),
            ),
        )
        .await?;
    Ok(())
}

async fn reconcile_quiesced(
    ctx: &ClusterCtx<'_>,
    manual_paused: bool,
    mut status: AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let res_name = cluster_resource_name(ctx.cluster);

    // Delete HPA first so it cannot scale Deployment back up during maintenance.
    ctx.api.delete_hpa(&ctx.ns, &res_name).await?;

    // Hold current_image so maintenance never rolls out a pending spec.image change.
    let held_image = status
        .current_image
        .clone()
        .unwrap_or_else(|| ctx.target_image.clone());
    let dep = build_deployment(
        ctx.cluster,
        DeploymentBuildOpts {
            image_override: Some(held_image),
            quiesced: true,
            skip_auto_migrate: ctx.cluster.spec.upgrade.run_migration_job,
        },
    );
    let applied = ctx.api.apply_deployment(&ctx.ns, &dep).await?;
    let ready_replicas = applied
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);

    // If paused mid-rollout verification, rewind Verifying -> RollingOut and clear the
    // verification timer condition so unpausing re-applies workloads cleanly with a fresh deadline.
    if status.upgrade_phase == UpgradePhase::Verifying {
        status.upgrade_phase = UpgradePhase::RollingOut;
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_ROLLOUT_VERIFYING,
                "False",
                "MaintenancePaused",
                "Rollout verification reset while cluster is paused; will re-rollout on resume",
                ctx.gen,
                ctx.now,
            ),
        );
    }

    let was_maintenance = status.phase == ClusterPhase::Maintenance;
    status.phase = ClusterPhase::Maintenance;
    status.desired_replicas = 0;
    status.ready_replicas = ready_replicas;

    let (reason, msg) = if let Some(ref owner) = status.maintenance_owner {
        (
            "RestoreMaintenance",
            format!("Cluster quiesced for restore maintenance owner '{owner}'"),
        )
    } else if manual_paused {
        (
            "ManualPause",
            "Cluster quiesced by spec.maintenance.paused=true".to_string(),
        )
    } else {
        ("Maintenance", "Cluster is in maintenance".to_string())
    };
    upsert_condition(
        &mut status.conditions,
        condition_at(CONDITION_READY, "False", reason, &msg, ctx.gen, ctx.now),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_MAINTENANCE,
            "True",
            reason,
            &msg,
            ctx.gen,
            ctx.now,
        ),
    );

    if !was_maintenance {
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal("ClusterQuiesced", "Quiesce", msg),
            )
            .await?;
    }

    ctx.api.update_cluster_status(ctx.cluster, status).await?;
    if ready_replicas > 0 {
        Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
    } else {
        Ok(ReconcileDecision::RequeueAfter(REQUEUE_MAINTENANCE_IDLE))
    }
}

async fn reconcile_steady_state(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let applied_dep = apply_cluster_workloads(ctx, None).await?;

    let desired = effective_desired_replicas(ctx.cluster, Some(&applied_dep), false);
    let ready = applied_dep
        .status
        .as_ref()
        .and_then(|s| s.ready_replicas)
        .unwrap_or(0);
    status.desired_replicas = desired;
    status.ready_replicas = ready;

    let (phase, ready_status, ready_reason) = if ready >= desired {
        (ClusterPhase::Ready, "True", "ClusterReady")
    } else {
        (ClusterPhase::Degraded, "False", "ReplicasNotReady")
    };
    status.phase = phase;
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            ready_status,
            ready_reason,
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
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_UPGRADING,
            "False",
            "Idle",
            "No upgrade in progress",
            ctx.gen,
            ctx.now,
        ),
    );

    let next_wait = reconcile_scheduled_backups(ctx, status).await?;
    if ready < desired {
        Ok(ReconcileDecision::RequeueAfter(REQUEUE_DEGRADED))
    } else {
        Ok(ReconcileDecision::RequeueAfter(
            next_wait
                .map(|d| d.clamp(REQUEUE_DEGRADED, REQUEUE_STEADY_DRIFT))
                .unwrap_or(REQUEUE_STEADY_DRIFT),
        ))
    }
}

pub(crate) async fn apply_cluster_workloads(
    ctx: &ClusterCtx<'_>,
    image_override: Option<String>,
) -> Result<Deployment, ControllerError> {
    let res_name = cluster_resource_name(ctx.cluster);

    ctx.api
        .apply_service(&ctx.ns, &build_service(ctx.cluster))
        .await?;

    if let Some(ingress) = build_ingress(ctx.cluster) {
        ctx.api.apply_ingress(&ctx.ns, &ingress).await?;
    } else {
        ctx.api.delete_ingress(&ctx.ns, &res_name).await?;
    }

    if let Some(pdb) = build_pdb(ctx.cluster) {
        ctx.api.apply_pdb(&ctx.ns, &pdb).await?;
    } else {
        ctx.api.delete_pdb(&ctx.ns, &res_name).await?;
    }

    if let Some(np) = build_network_policy(ctx.cluster) {
        ctx.api.apply_network_policy(&ctx.ns, &np).await?;
    } else {
        ctx.api.delete_network_policy(&ctx.ns, &res_name).await?;
    }

    if let Some(sm) = build_service_monitor(ctx.cluster) {
        if let Err(err) = ctx.api.apply_service_monitor(&ctx.ns, &res_name, &sm).await {
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::warning(
                        "ServiceMonitorApplyFailed",
                        "ReconcileServiceMonitor",
                        format!("Best-effort ServiceMonitor apply skipped: {err}"),
                    ),
                )
                .await?;
        }
    } else {
        let _ = ctx.api.delete_service_monitor(&ctx.ns, &res_name).await;
    }

    let dep = build_deployment(
        ctx.cluster,
        DeploymentBuildOpts {
            image_override,
            quiesced: false,
            skip_auto_migrate: ctx.cluster.spec.upgrade.run_migration_job,
        },
    );
    let applied = ctx.api.apply_deployment(&ctx.ns, &dep).await?;

    if let Some(hpa) = build_hpa(ctx.cluster) {
        ctx.api.apply_hpa(&ctx.ns, &hpa).await?;
    } else {
        ctx.api.delete_hpa(&ctx.ns, &res_name).await?;
    }

    Ok(applied)
}

pub(crate) fn effective_desired_replicas(
    cluster: &AgiStackCluster,
    deployment: Option<&Deployment>,
    quiesced: bool,
) -> i32 {
    if quiesced {
        return 0;
    }
    let dep_replicas = deployment
        .and_then(|d| d.spec.as_ref())
        .and_then(|s| s.replicas);
    if cluster.spec.autoscaling.enabled {
        dep_replicas
            .filter(|&r| r > 0)
            .map(|r| r.max(cluster.spec.autoscaling.min_replicas))
            .unwrap_or(cluster.spec.autoscaling.min_replicas)
    } else {
        dep_replicas.unwrap_or(cluster.spec.replicas)
    }
}
