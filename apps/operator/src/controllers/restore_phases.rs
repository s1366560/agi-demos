//! Post-validation phases for `AgiStackRestore`: QuiescingCluster, Restoring,
//! PostRestoreMigrate, ResumingCluster, and Verifying.

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use crate::builders::{build_migration_job, build_restore_job, cluster_resource_name};
use crate::crd::{
    upsert_condition, AgiStackRestoreStatus, ClusterPhase, RestorePhase, UpgradePhase,
};

use super::restore::{
    fail_restore, RestoreCtx, CONDITION_READY, CONDITION_VERIFYING, REQUEUE_FAST, REQUEUE_POLL,
};
use super::{
    condition_at, is_job_failed, is_job_succeeded, is_restore_active, job_failure_reason,
    make_k8s_name, parse_termination_summary, ControllerError, K8sEventSpec, ReconcileDecision,
};

pub(crate) async fn reconcile_quiescing(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let mut cluster_status = ctx.cluster.status.clone().unwrap_or_default();
    if cluster_status.maintenance_owner.as_deref() != Some(ctx.name.as_str()) {
        if cluster_status.upgrade_phase != UpgradePhase::Idle {
            return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
        }
        if let Some(ref other) = cluster_status.maintenance_owner {
            if let Some(owner_cr) = ctx.api.get_restore(&ctx.ns, other).await? {
                if is_restore_active(&owner_cr) {
                    return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
                }
            }
        }
        cluster_status.maintenance_owner = Some(ctx.name.clone());
        ctx.api
            .update_cluster_status(ctx.cluster, cluster_status)
            .await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    let res_name = cluster_resource_name(ctx.cluster);
    if ctx.api.get_hpa(&ctx.ns, &res_name).await?.is_some() {
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }
    if let Some(dep) = ctx.api.get_deployment(&ctx.ns, &res_name).await? {
        let spec_replicas = dep.spec.as_ref().and_then(|s| s.replicas);
        let ready = dep
            .status
            .as_ref()
            .and_then(|s| s.ready_replicas)
            .unwrap_or(0);
        let available = dep
            .status
            .as_ref()
            .and_then(|s| s.available_replicas)
            .unwrap_or(0);
        let total = dep.status.as_ref().and_then(|s| s.replicas).unwrap_or(0);
        if spec_replicas != Some(0) || ready != 0 || available != 0 || total != 0 {
            status.message = Some(format!(
                "Waiting for Deployment '{res_name}' to drain (spec.replicas={spec_replicas:?}, total={total}, ready={ready})"
            ));
            ctx.api.update_restore_status(ctx.restore, status).await?;
            return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
        }
    }

    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "ClusterQuiesced",
                "QuiesceCluster",
                format!(
                    "Cluster '{}' is safely quiesced (HPA absent, 0 pods)",
                    ctx.cluster.name_any()
                ),
            ),
        )
        .await?;

    start_restore_job(ctx, status).await
}

pub(crate) async fn start_restore_job(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let source = ctx.require_source()?;
    let restore_job_name = status.restore_job_name.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-restore", ctx.name),
            &format!("restore:{}:{:?}", ctx.name, ctx.gen),
        )
    });
    if ctx.api.get_job(&ctx.ns, &restore_job_name).await?.is_none() {
        let job = build_restore_job(
            ctx.cluster,
            ctx.restore,
            &source.destination,
            &source.manifest_key,
            &source.tools_image,
            false,
            &restore_job_name,
        );
        ctx.api.create_job(&ctx.ns, &job).await?;
    }

    status.phase = RestorePhase::Restoring;
    status.restore_job_name = Some(restore_job_name.clone());
    status.message = Some(format!(
        "Restoring PostgreSQL and S3 via Job '{restore_job_name}'"
    ));
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "False",
            "Restoring",
            format!("Restore job '{restore_job_name}' running"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "RestoreJobCreated",
                "RunRestore",
                format!("Created restore Job '{restore_job_name}'"),
            ),
        )
        .await?;
    ctx.api.update_restore_status(ctx.restore, status).await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

pub(crate) async fn reconcile_restoring(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let restore_job_name = status.restore_job_name.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-restore", ctx.name),
            &format!("restore:{}:{:?}", ctx.name, ctx.gen),
        )
    });
    let Some(job) = ctx.api.get_job(&ctx.ns, &restore_job_name).await? else {
        return start_restore_job(ctx, status).await;
    };

    if is_job_failed(&job) {
        // Leave cluster SAFELY QUIESCED (do NOT clear maintenance_owner!).
        let raw_term = ctx
            .api
            .get_job_termination_message(&ctx.ns, &restore_job_name)
            .await?;
        let msg = parse_termination_summary(raw_term.as_deref())
            .and_then(|s| s.message)
            .or_else(|| job_failure_reason(&job))
            .unwrap_or_else(|| format!("Restore job '{restore_job_name}' failed"));
        return fail_restore(
            ctx,
            status,
            "RestoreFailed",
            format!("{msg} (cluster remains safely quiesced)"),
        )
        .await;
    }

    if !is_job_succeeded(&job) {
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    let raw_term = ctx
        .api
        .get_job_termination_message(&ctx.ns, &restore_job_name)
        .await?;
    if let Some(summary) = parse_termination_summary(raw_term.as_deref()) {
        if !summary.ok {
            let msg = summary
                .message
                .unwrap_or_else(|| "Restore runner reported ok=false".to_string());
            return fail_restore(
                ctx,
                status,
                "RestoreFailed",
                format!("{msg} (cluster remains safely quiesced)"),
            )
            .await;
        }
    }

    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "RestoreJobSucceeded",
                "RunRestore",
                format!("Restore job '{restore_job_name}' succeeded"),
            ),
        )
        .await?;

    if ctx.restore.spec.run_post_restore_migration {
        let mig_job_name = status.migration_job_name.clone().unwrap_or_else(|| {
            make_k8s_name(
                &format!("{}-migrate", ctx.name),
                &format!("post-migrate:{}:{:?}", ctx.name, ctx.gen),
            )
        });
        let target_image = ctx
            .cluster
            .status
            .as_ref()
            .and_then(|s| s.current_image.clone())
            .unwrap_or_else(|| ctx.cluster.spec.image.resolved_image());
        if ctx.api.get_job(&ctx.ns, &mig_job_name).await?.is_none() {
            let job = build_migration_job(ctx.cluster, &target_image, &mig_job_name);
            ctx.api.create_job(&ctx.ns, &job).await?;
        }
        status.phase = RestorePhase::PostRestoreMigrate;
        status.migration_job_name = Some(mig_job_name.clone());
        status.message = Some(format!(
            "Running post-restore migration Job '{mig_job_name}'"
        ));
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "False",
                "PostRestoreMigrate",
                format!("Post-restore migration job '{mig_job_name}' running"),
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal(
                    "PostRestoreMigrationCreated",
                    "PostRestoreMigrate",
                    format!("Created post-restore migration Job '{mig_job_name}'"),
                ),
            )
            .await?;
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    transition_after_data_restore(ctx, status).await
}

pub(crate) async fn reconcile_post_migrate(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let mig_job_name = status.migration_job_name.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-migrate", ctx.name),
            &format!("post-migrate:{}:{:?}", ctx.name, ctx.gen),
        )
    });
    let Some(job) = ctx.api.get_job(&ctx.ns, &mig_job_name).await? else {
        let target_image = ctx
            .cluster
            .status
            .as_ref()
            .and_then(|s| s.current_image.clone())
            .unwrap_or_else(|| ctx.cluster.spec.image.resolved_image());
        let job = build_migration_job(ctx.cluster, &target_image, &mig_job_name);
        ctx.api.create_job(&ctx.ns, &job).await?;
        status.migration_job_name = Some(mig_job_name);
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    };

    if is_job_failed(&job) {
        // Leave cluster SAFELY QUIESCED on migration failure!
        let reason = job_failure_reason(&job)
            .unwrap_or_else(|| format!("Post-restore migration job '{mig_job_name}' failed"));
        return fail_restore(
            ctx,
            status,
            "PostRestoreMigrationFailed",
            format!("{reason} (cluster remains safely quiesced)"),
        )
        .await;
    }

    if !is_job_succeeded(&job) {
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "PostRestoreMigrationSucceeded",
                "PostRestoreMigrate",
                format!("Post-restore migration job '{mig_job_name}' succeeded"),
            ),
        )
        .await?;

    transition_after_data_restore(ctx, status).await
}

async fn transition_after_data_restore(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let mut cluster_status = ctx.cluster.status.clone().unwrap_or_default();
    let holds_lock = cluster_status.maintenance_owner.as_deref() == Some(ctx.name.as_str());

    if ctx.restore.spec.suspend_cluster_during_restore || holds_lock {
        if holds_lock {
            cluster_status.maintenance_owner = None;
            ctx.api
                .update_cluster_status(ctx.cluster, cluster_status)
                .await?;
        }
        status.phase = RestorePhase::ResumingCluster;
        status.message = Some("Released maintenance lock; resuming cluster workloads".to_string());
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "False",
                "ResumingCluster",
                "Released maintenance lock; waiting for cluster workloads to resume",
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal(
                    "ClusterResuming",
                    "ResumeCluster",
                    format!(
                        "Released maintenance lock on cluster '{}'",
                        ctx.cluster.name_any()
                    ),
                ),
            )
            .await?;
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_FAST));
    }

    enter_verifying(ctx, status).await
}

pub(crate) async fn reconcile_resuming(
    ctx: &RestoreCtx<'_>,
    status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let mut cluster_status = ctx.cluster.status.clone().unwrap_or_default();
    if cluster_status.maintenance_owner.as_deref() == Some(ctx.name.as_str()) {
        cluster_status.maintenance_owner = None;
        ctx.api
            .update_cluster_status(ctx.cluster, cluster_status)
            .await?;
    }
    enter_verifying(ctx, status).await
}

async fn enter_verifying(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    status.phase = RestorePhase::Verifying;
    status.message = Some("Waiting for restored cluster to report Ready".to_string());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_VERIFYING,
            "True",
            "VerifyingCluster",
            "Waiting for cluster readiness after restore",
            ctx.gen,
            ctx.now,
        ),
    );
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "False",
            "Verifying",
            "Verifying restored cluster readiness",
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "RestoreVerifying",
                "VerifyCluster",
                "Waiting for cluster to reach Ready phase with desired replicas",
            ),
        )
        .await?;
    ctx.api.update_restore_status(ctx.restore, status).await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

pub(crate) async fn reconcile_verifying(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let c_status = ctx.cluster.status.clone().unwrap_or_default();
    let expected_min = if ctx.cluster.spec.autoscaling.enabled {
        ctx.cluster.spec.autoscaling.min_replicas
    } else {
        ctx.cluster.spec.replicas
    };
    let desired_ok = c_status.desired_replicas >= expected_min;
    let ready_ok = c_status.ready_replicas >= c_status.desired_replicas && desired_ok;

    if c_status.phase == ClusterPhase::Ready && c_status.maintenance_owner.is_none() && ready_ok {
        status.phase = RestorePhase::Succeeded;
        status.completed_at = Some(ctx.now.to_rfc3339());
        status.message = Some("Restore completed and cluster verified Ready".to_string());
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_VERIFYING,
                "False",
                "Verified",
                "Cluster verified Ready",
                ctx.gen,
                ctx.now,
            ),
        );
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "True",
                "Succeeded",
                "Restore completed and cluster is Ready",
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal(
                    "RestoreSucceeded",
                    "CompleteRestore",
                    format!(
                        "Restore succeeded and cluster '{}' is Ready ({}/{})",
                        ctx.cluster.name_any(),
                        c_status.ready_replicas,
                        c_status.desired_replicas
                    ),
                ),
            )
            .await?;
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::AwaitChange);
    }

    if let Some(verify_cond) = status
        .conditions
        .iter()
        .find(|c| c.type_ == CONDITION_VERIFYING && c.status == "True")
    {
        if let Ok(started) = DateTime::parse_from_rfc3339(&verify_cond.last_transition_time) {
            let elapsed = ctx.now.signed_duration_since(started.with_timezone(&Utc));
            if elapsed.num_seconds()
                >= i64::from(ctx.cluster.spec.upgrade.progress_deadline_seconds)
            {
                return fail_restore(
                    ctx,
                    status,
                    "RestoreVerificationTimedOut",
                    format!(
                        "Cluster '{}' did not reach Ready within {}s after restore",
                        ctx.cluster.name_any(),
                        ctx.cluster.spec.upgrade.progress_deadline_seconds
                    ),
                )
                .await;
            }
        }
    }

    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}
