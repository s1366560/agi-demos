//! Reconciler state machine for `AgiStackRestore`.
//!
//! Enforces disjoint S3 purge validation before locking/quiescing (Review Focus #4), strict
//! mutual exclusion with active upgrades and active restores, preemption of dead/failed
//! maintenance locks, validation-before-quiesce, and delegates post-validation phases to
//! `restore_phases`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::ObjectReference;
use kube::{Resource, ResourceExt};

use crate::backup_exec::{
    ensure_key_under_prefix, object_parent_prefix, validate_disjoint_s3_prefixes,
};
use crate::builders::build_restore_job;
use crate::crd::{
    upsert_condition, AgiStackCluster, AgiStackRestore, AgiStackRestoreStatus, BackupPhase,
    RestorePhase, S3BackupDestination, UpgradePhase,
};

use super::restore_phases::{
    reconcile_post_migrate, reconcile_quiescing, reconcile_restoring, reconcile_resuming,
    reconcile_verifying, start_restore_job,
};
use super::{
    condition_at, is_job_failed, is_job_succeeded, is_restore_active, job_failure_reason,
    make_k8s_name, parse_termination_summary, resolve_tools_image, ControllerConfig,
    ControllerError, K8sApiPort, K8sEventSpec, ReconcileDecision,
};

pub(crate) const REQUEUE_FAST: Duration = Duration::from_secs(1);
pub(crate) const REQUEUE_POLL: Duration = Duration::from_secs(5);
pub(crate) const CONDITION_READY: &str = "Ready";
pub(crate) const CONDITION_VERIFYING: &str = "Verifying";

pub(crate) struct ResolvedRestoreSource {
    pub(crate) destination: S3BackupDestination,
    pub(crate) manifest_key: String,
    pub(crate) tools_image: String,
}

enum SourceResolution {
    Ready(Box<ResolvedRestoreSource>),
    Waiting(String),
    Failed {
        reason: &'static str,
        message: String,
    },
}

pub(crate) struct RestoreCtx<'a> {
    pub(crate) restore: &'a AgiStackRestore,
    pub(crate) cluster: &'a AgiStackCluster,
    pub(crate) source: Option<&'a ResolvedRestoreSource>,
    pub(crate) api: &'a dyn K8sApiPort,
    pub(crate) ns: String,
    pub(crate) name: String,
    pub(crate) gen: Option<i64>,
    pub(crate) obj_ref: ObjectReference,
    pub(crate) now: DateTime<Utc>,
}

impl<'a> RestoreCtx<'a> {
    pub(crate) fn require_source(&self) -> Result<&'a ResolvedRestoreSource, ControllerError> {
        self.source.ok_or_else(|| {
            ControllerError::Validation(
                "restore source destination and manifestKey are required in this phase".into(),
            )
        })
    }
}

/// Reconcile an `AgiStackRestore` CR.
pub async fn reconcile_restore(
    restore: &AgiStackRestore,
    api: &dyn K8sApiPort,
    config: &ControllerConfig,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
) -> Result<ReconcileDecision, ControllerError> {
    // Deleting a Failed restore MUST NOT auto-unquiesce the cluster (Review Focus #2).
    if restore.metadata.deletion_timestamp.is_some() {
        return Ok(ReconcileDecision::AwaitChange);
    }

    let now = clock();
    let ns = restore.namespace().unwrap_or_else(|| "default".to_string());
    let name = restore.name_any();
    let gen = restore.metadata.generation;
    let obj_ref = restore.object_ref(&());
    let mut status = restore.status.clone().unwrap_or_default();

    if matches!(status.phase, RestorePhase::Succeeded | RestorePhase::Failed) {
        return Ok(ReconcileDecision::AwaitChange);
    }

    // 1. Self-contained validation BEFORE reading/touching cluster locks.
    if let Err(err) = restore.spec.validate() {
        return fail_restore_early(
            restore,
            status,
            &obj_ref,
            "RestoreValidationFailed",
            err,
            api,
            now,
        )
        .await;
    }

    let Some(cluster) = api
        .get_cluster(&ns, restore.spec.cluster_ref.trim())
        .await?
    else {
        return fail_restore_early(
            restore,
            status,
            &obj_ref,
            "ClusterNotFound",
            format!(
                "Referenced AgiStackCluster '{}' not found in namespace '{ns}'",
                restore.spec.cluster_ref
            ),
            api,
            now,
        )
        .await;
    };

    // 2. Phases after restore Job creation (existing Restoring Job, PostRestoreMigrate,
    // ResumingCluster, Verifying) do not require the source AgiStackBackup CR to still exist.
    let needs_source = match status.phase {
        RestorePhase::Pending | RestorePhase::Validating | RestorePhase::QuiescingCluster => true,
        RestorePhase::Restoring => match status.restore_job_name.as_deref() {
            Some(job_name) => api.get_job(&ns, job_name).await?.is_none(),
            None => true,
        },
        RestorePhase::PostRestoreMigrate
        | RestorePhase::ResumingCluster
        | RestorePhase::Verifying
        | RestorePhase::Succeeded
        | RestorePhase::Failed => false,
    };
    let resolved_source = if needs_source {
        match resolve_and_validate_source(restore, &cluster, &ns, config, api).await? {
            SourceResolution::Ready(src) => Some(*src),
            SourceResolution::Waiting(msg) => {
                status.phase = RestorePhase::Pending;
                status.message = Some(msg.clone());
                upsert_condition(
                    &mut status.conditions,
                    condition_at(
                        CONDITION_READY,
                        "False",
                        "WaitingForBackupCompletion",
                        &msg,
                        gen,
                        now,
                    ),
                );
                api.update_restore_status(restore, status).await?;
                return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
            }
            SourceResolution::Failed { reason, message } => {
                return fail_restore_early(restore, status, &obj_ref, reason, message, api, now)
                    .await;
            }
        }
    } else {
        None
    };

    let ctx = RestoreCtx {
        restore,
        cluster: &cluster,
        source: resolved_source.as_ref(),
        api,
        ns,
        name,
        gen,
        obj_ref,
        now,
    };

    // 3. Drive the 8-phase restore state machine.
    match status.phase {
        RestorePhase::Pending => reconcile_pending(&ctx, status).await,
        RestorePhase::Validating => reconcile_validating(&ctx, status).await,
        RestorePhase::QuiescingCluster => reconcile_quiescing(&ctx, status).await,
        RestorePhase::Restoring => reconcile_restoring(&ctx, status).await,
        RestorePhase::PostRestoreMigrate => reconcile_post_migrate(&ctx, status).await,
        RestorePhase::ResumingCluster => reconcile_resuming(&ctx, status).await,
        RestorePhase::Verifying => reconcile_verifying(&ctx, status).await,
        RestorePhase::Succeeded | RestorePhase::Failed => Ok(ReconcileDecision::AwaitChange),
    }
}

async fn resolve_and_validate_source(
    restore: &AgiStackRestore,
    cluster: &AgiStackCluster,
    ns: &str,
    config: &ControllerConfig,
    api: &dyn K8sApiPort,
) -> Result<SourceResolution, ControllerError> {
    let (destination, manifest_key) = if let Some(ref ext) = restore.spec.external_source {
        (ext.destination.clone(), ext.manifest_key.clone())
    } else if let Some(ref backup_name) = restore.spec.backup_ref {
        let Some(backup) = api.get_backup(ns, backup_name.trim()).await? else {
            return Ok(SourceResolution::Failed {
                reason: "BackupNotFound",
                message: format!(
                    "Referenced AgiStackBackup '{backup_name}' not found in namespace '{ns}'"
                ),
            });
        };
        let phase = backup
            .status
            .as_ref()
            .map(|s| s.phase)
            .unwrap_or(BackupPhase::Pending);
        match phase {
            BackupPhase::Pending | BackupPhase::Running => {
                return Ok(SourceResolution::Waiting(format!(
                    "Waiting for AgiStackBackup '{backup_name}' to complete"
                )));
            }
            BackupPhase::Failed => {
                return Ok(SourceResolution::Failed {
                    reason: "BackupFailed",
                    message: format!(
                        "Referenced AgiStackBackup '{backup_name}' is in Failed phase"
                    ),
                });
            }
            BackupPhase::Succeeded => {}
        }
        let resolved_dest = if let Some(dest) = backup.spec.destination.clone() {
            Some(dest)
        } else {
            let source_cluster_name = backup.spec.cluster_ref.trim();
            if source_cluster_name == cluster.name_any() {
                cluster.spec.backup.as_ref().map(|b| b.destination.clone())
            } else {
                api.get_cluster(ns, source_cluster_name)
                    .await?
                    .and_then(|src| src.spec.backup.map(|b| b.destination))
            }
        };
        let Some(dest) = resolved_dest else {
            return Ok(SourceResolution::Failed {
                reason: "BackupDestinationMissing",
                message: format!(
                    "Cannot resolve backup destination for AgiStackBackup '{backup_name}' (source cluster '{}')",
                    backup.spec.cluster_ref
                ),
            });
        };
        let Some(mk) = backup
            .status
            .as_ref()
            .and_then(|s| s.manifest_key.clone())
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(SourceResolution::Failed {
                reason: "BackupManifestMissing",
                message: format!(
                    "AgiStackBackup '{backup_name}' succeeded without recording status.manifestKey"
                ),
            });
        };
        (dest, mk)
    } else {
        return Ok(SourceResolution::Failed {
            reason: "RestoreValidationFailed",
            message: "Restore must specify backupRef or externalSource".to_string(),
        });
    };

    // Review Focus #4: validate disjoint S3 prefixes BEFORE locking or quiescing cluster!
    if let Err(err) = restore
        .spec
        .validate_with_cluster(&cluster.spec, Some(&destination))
    {
        return Ok(SourceResolution::Failed {
            reason: "RestoreValidationFailed",
            message: err,
        });
    }
    if let Err(err) =
        ensure_key_under_prefix(&manifest_key, destination.prefix.as_deref(), "manifestKey")
    {
        return Ok(SourceResolution::Failed {
            reason: "RestoreValidationFailed",
            message: err,
        });
    }
    if restore.spec.purge_s3_prefix_before_restore {
        if let Err(err) = validate_disjoint_s3_prefixes(
            &cluster.spec.storage.s3.bucket,
            cluster.spec.storage.s3.key_prefix.as_deref(),
            &destination.bucket,
            object_parent_prefix(&manifest_key),
            true,
        ) {
            return Ok(SourceResolution::Failed {
                reason: "RestoreValidationFailed",
                message: err,
            });
        }
    }

    let tools_image = resolve_tools_image(
        restore.spec.tools_image.as_deref(),
        cluster
            .spec
            .backup
            .as_ref()
            .and_then(|b| b.tools_image.as_deref()),
        config,
    );

    Ok(SourceResolution::Ready(Box::new(ResolvedRestoreSource {
        destination,
        manifest_key,
        tools_image,
    })))
}

async fn reconcile_pending(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let source = ctx.require_source()?;
    let cluster_status = ctx.cluster.status.clone().unwrap_or_default();

    // Mutual exclusion: wait while cluster upgrade is active.
    if cluster_status.upgrade_phase != UpgradePhase::Idle {
        let msg = format!(
            "Waiting for active cluster upgrade ({:?}) to complete before restore",
            cluster_status.upgrade_phase
        );
        status.phase = RestorePhase::Pending;
        status.message = Some(msg.clone());
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "False",
                "WaitingForUpgradeCompletion",
                &msg,
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal("WaitingForUpgradeCompletion", "QueueRestore", msg),
            )
            .await?;
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    // Check existing maintenance_owner lock: queue behind active restore, OR preempt dead/Failed owner!
    if let Some(existing_owner) = cluster_status.maintenance_owner.clone() {
        if existing_owner != ctx.name {
            if let Some(owner_cr) = ctx.api.get_restore(&ctx.ns, &existing_owner).await? {
                if is_restore_active(&owner_cr) {
                    let msg = format!(
                        "Waiting for active AgiStackRestore '{existing_owner}' holding maintenance lock"
                    );
                    status.phase = RestorePhase::Pending;
                    status.message = Some(msg.clone());
                    upsert_condition(
                        &mut status.conditions,
                        condition_at(
                            CONDITION_READY,
                            "False",
                            "WaitingForActiveRestore",
                            &msg,
                            ctx.gen,
                            ctx.now,
                        ),
                    );
                    ctx.api.update_restore_status(ctx.restore, status).await?;
                    return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
                }
            }

            // Preempt dead/deleted/Failed maintenance owner immediately so cluster stays quiesced
            // under this restore CR's ownership while validating.
            let mut next_cluster_status = cluster_status;
            next_cluster_status.maintenance_owner = Some(ctx.name.clone());
            ctx.api
                .update_cluster_status(ctx.cluster, next_cluster_status)
                .await?;
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::normal(
                        "MaintenanceLockPreempted",
                        "PreemptLock",
                        format!(
                            "Preempted inactive maintenance lock from '{existing_owner}' for restore '{}'",
                            ctx.name
                        ),
                    ),
                )
                .await?;
        }
    }

    // Notice: if cluster.status.maintenance_owner was None (healthy cluster), we DO NOT acquire
    // maintenance_owner yet so validation failures never quiesce a healthy running cluster!
    let val_job_name = status.validation_job_name.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-validate", ctx.name),
            &format!("validate:{}:{:?}", ctx.name, ctx.gen),
        )
    });
    if ctx.api.get_job(&ctx.ns, &val_job_name).await?.is_none() {
        let job = build_restore_job(
            ctx.cluster,
            ctx.restore,
            &source.destination,
            &source.manifest_key,
            &source.tools_image,
            true,
            &val_job_name,
        );
        ctx.api.create_job(&ctx.ns, &job).await?;
    }

    status.phase = RestorePhase::Validating;
    status.validation_job_name = Some(val_job_name.clone());
    status
        .started_at
        .get_or_insert_with(|| ctx.now.to_rfc3339());
    status.message = Some(format!(
        "Validating backup manifest via Job '{val_job_name}'"
    ));
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "False",
            "Validating",
            format!("Validation job '{val_job_name}' running"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "ValidationJobCreated",
                "ValidateBackup",
                format!("Created restore validation Job '{val_job_name}'"),
            ),
        )
        .await?;
    ctx.api.update_restore_status(ctx.restore, status).await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

async fn reconcile_validating(
    ctx: &RestoreCtx<'_>,
    mut status: AgiStackRestoreStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let source = ctx.require_source()?;
    let val_job_name = status.validation_job_name.clone().unwrap_or_else(|| {
        make_k8s_name(
            &format!("{}-validate", ctx.name),
            &format!("validate:{}:{:?}", ctx.name, ctx.gen),
        )
    });

    let Some(job) = ctx.api.get_job(&ctx.ns, &val_job_name).await? else {
        let job = build_restore_job(
            ctx.cluster,
            ctx.restore,
            &source.destination,
            &source.manifest_key,
            &source.tools_image,
            true,
            &val_job_name,
        );
        ctx.api.create_job(&ctx.ns, &job).await?;
        status.validation_job_name = Some(val_job_name);
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    };

    if is_job_failed(&job) {
        let raw_term = ctx
            .api
            .get_job_termination_message(&ctx.ns, &val_job_name)
            .await?;
        let msg = parse_termination_summary(raw_term.as_deref())
            .and_then(|s| s.message)
            .or_else(|| job_failure_reason(&job))
            .unwrap_or_else(|| format!("Validation job '{val_job_name}' failed"));
        return fail_restore(ctx, status, "RestoreValidationFailed", msg).await;
    }

    if !is_job_succeeded(&job) {
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    let raw_term = ctx
        .api
        .get_job_termination_message(&ctx.ns, &val_job_name)
        .await?;
    if let Some(summary) = parse_termination_summary(raw_term.as_deref()) {
        if !summary.ok {
            let msg = summary
                .message
                .unwrap_or_else(|| "Validation runner reported ok=false".to_string());
            return fail_restore(ctx, status, "RestoreValidationFailed", msg).await;
        }
    }

    // Enforce mutual exclusion against active upgrades and active restores BEFORE either
    // quiescing or launching a non-suspended restore Job, and emit ValidationSucceeded once.
    let mut cluster_status = ctx.cluster.status.clone().unwrap_or_default();
    if cluster_status.upgrade_phase != UpgradePhase::Idle {
        let msg = "Validation succeeded; waiting for cluster upgrade to finish".to_string();
        status.message = Some(msg.clone());
        upsert_condition(
            &mut status.conditions,
            condition_at(
                CONDITION_READY,
                "False",
                "WaitingForUpgradeCompletion",
                &msg,
                ctx.gen,
                ctx.now,
            ),
        );
        ctx.api.update_restore_status(ctx.restore, status).await?;
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    if cluster_status.maintenance_owner.as_deref() != Some(ctx.name.as_str()) {
        if let Some(ref other) = cluster_status.maintenance_owner {
            if let Some(owner_cr) = ctx.api.get_restore(&ctx.ns, other).await? {
                if is_restore_active(&owner_cr) {
                    let msg = format!("Waiting for active restore '{other}' to release lock");
                    status.message = Some(msg.clone());
                    upsert_condition(
                        &mut status.conditions,
                        condition_at(
                            CONDITION_READY,
                            "False",
                            "WaitingForActiveRestore",
                            &msg,
                            ctx.gen,
                            ctx.now,
                        ),
                    );
                    ctx.api.update_restore_status(ctx.restore, status).await?;
                    return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
                }
            }
        }
    }

    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "ValidationSucceeded",
                "ValidateBackup",
                format!("Validation job '{val_job_name}' succeeded"),
            ),
        )
        .await?;

    if !ctx.restore.spec.suspend_cluster_during_restore {
        return start_restore_job(ctx, status).await;
    }

    if cluster_status.maintenance_owner.as_deref() != Some(ctx.name.as_str()) {
        cluster_status.maintenance_owner = Some(ctx.name.clone());
        ctx.api
            .update_cluster_status(ctx.cluster, cluster_status)
            .await?;
    }

    status.phase = RestorePhase::QuiescingCluster;
    status.message = Some("Quiescing cluster HPA and Deployment replicas to 0".to_string());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "False",
            "QuiescingCluster",
            "Waiting for cluster HPA deletion and Deployment scale-down to 0",
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "ClusterQuiesceRequested",
                "QuiesceCluster",
                format!(
                    "Acquired maintenance lock on cluster '{}' for restore '{}'",
                    ctx.cluster.name_any(),
                    ctx.name
                ),
            ),
        )
        .await?;
    ctx.api.update_restore_status(ctx.restore, status).await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

pub(crate) async fn fail_restore(
    ctx: &RestoreCtx<'_>,
    status: AgiStackRestoreStatus,
    reason: &str,
    message: String,
) -> Result<ReconcileDecision, ControllerError> {
    fail_restore_early(
        ctx.restore,
        status,
        &ctx.obj_ref,
        reason,
        message,
        ctx.api,
        ctx.now,
    )
    .await
}

async fn fail_restore_early(
    restore: &AgiStackRestore,
    mut status: AgiStackRestoreStatus,
    obj_ref: &ObjectReference,
    reason: &str,
    message: String,
    api: &dyn K8sApiPort,
    now: DateTime<Utc>,
) -> Result<ReconcileDecision, ControllerError> {
    status.phase = RestorePhase::Failed;
    status.completed_at = Some(now.to_rfc3339());
    status.message = Some(message.clone());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_READY,
            "False",
            reason,
            &message,
            restore.metadata.generation,
            now,
        ),
    );
    api.emit_event(obj_ref, K8sEventSpec::warning(reason, "Restore", message))
        .await?;
    api.update_restore_status(restore, status).await?;
    Ok(ReconcileDecision::AwaitChange)
}
