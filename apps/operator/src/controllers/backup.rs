//! Reconciler state machine for `AgiStackBackup`.
//!
//! Manages the `backup.agistack.io/s3-cleanup` finalizer, validates recursive self-backup safety,
//! orchestrates `agistack-operator backup-exec` Jobs, captures `TerminationSummary` metadata into
//! status, and cleans up remote S3 backup prefixes on deletion when `deleteRemoteOnDelete=true`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::ObjectReference;
use kube::{Resource, ResourceExt};

use crate::backup_exec::{backup_root_prefix, object_parent_prefix, validate_backup_s3_prefixes};
use crate::builders::build_backup_job;
use crate::crd::{
    upsert_condition, AgiStackBackup, AgiStackBackupStatus, BackupPhase, S3BackupDestination,
    BACKUP_CLEANUP_FINALIZER,
};

use super::remote_cleaner::validate_remote_cleanup_prefix;
use super::{
    condition_at, is_job_failed, is_job_succeeded, job_failure_reason, make_k8s_name,
    parse_termination_summary, resolve_tools_image, ControllerConfig, ControllerError, K8sApiPort,
    K8sEventSpec, ReconcileDecision,
};

const REQUEUE_POLL: Duration = Duration::from_secs(5);
const CONDITION_COMPLETED: &str = "Completed";

struct BackupCtx<'a> {
    api: &'a dyn K8sApiPort,
    ns: String,
    name: String,
    gen: Option<i64>,
    obj_ref: ObjectReference,
    now: DateTime<Utc>,
}

/// Reconcile an `AgiStackBackup` CR.
pub async fn reconcile_backup(
    backup: &AgiStackBackup,
    api: &dyn K8sApiPort,
    config: &ControllerConfig,
    clock: &(dyn Fn() -> DateTime<Utc> + Sync),
) -> Result<ReconcileDecision, ControllerError> {
    let ctx = BackupCtx {
        api,
        ns: backup.namespace().unwrap_or_else(|| "default".to_string()),
        name: backup.name_any(),
        gen: backup.metadata.generation,
        obj_ref: backup.object_ref(&()),
        now: clock(),
    };

    // 1. Handle deletion / finalizer cleanup path.
    if backup.metadata.deletion_timestamp.is_some() {
        return reconcile_backup_deletion(&ctx, backup).await;
    }

    let existing_status = backup.status.clone().unwrap_or_default();
    if matches!(
        existing_status.phase,
        BackupPhase::Succeeded | BackupPhase::Failed
    ) {
        return Ok(ReconcileDecision::AwaitChange);
    }

    // 2. Validate backup spec before attaching finalizers so invalid CRs are never wedged.
    if let Err(err) = backup.spec.validate() {
        return fail_backup(&ctx, backup, existing_status, "InvalidSpec", err).await;
    }

    // 3. Ensure s3-cleanup finalizer is attached before creating Jobs.
    let current_backup = ensure_cleanup_finalizer(&ctx, backup).await?;
    let mut status = current_backup.status.clone().unwrap_or_default();

    // 4. Resolve cluster + destination and check recursive S3 guard.
    let Some(cluster) = ctx
        .api
        .get_cluster(&ctx.ns, current_backup.spec.cluster_ref.trim())
        .await?
    else {
        return fail_backup(
            &ctx,
            &current_backup,
            status,
            "ClusterNotFound",
            format!(
                "Referenced AgiStackCluster '{}' not found in namespace '{}'",
                current_backup.spec.cluster_ref, ctx.ns
            ),
        )
        .await;
    };

    let Some(dest) = current_backup
        .spec
        .destination
        .as_ref()
        .or_else(|| cluster.spec.backup.as_ref().map(|b| &b.destination))
    else {
        return fail_backup(
            &ctx,
            &current_backup,
            status,
            "BackupDestinationMissing",
            "No backup S3 destination configured on AgiStackBackup or AgiStackCluster".to_string(),
        )
        .await;
    };

    if let Err(err) = validate_backup_s3_prefixes(
        &cluster.spec.storage.s3.bucket,
        cluster.spec.storage.s3.key_prefix.as_deref(),
        &dest.bucket,
        dest.prefix.as_deref(),
        current_backup.spec.include_s3_artifacts,
    ) {
        return fail_backup(&ctx, &current_backup, status, "BackupValidationFailed", err).await;
    }

    let tools_image = resolve_tools_image(
        current_backup.spec.tools_image.as_deref(),
        cluster
            .spec
            .backup
            .as_ref()
            .and_then(|b| b.tools_image.as_deref()),
        config,
    );

    let job_name = status
        .job_name
        .clone()
        .unwrap_or_else(|| make_k8s_name(&format!("backup-{}", ctx.name), &ctx.name));

    // 5. Observe existing Job or launch a new backup Job.
    if let Some(job) = ctx.api.get_job(&ctx.ns, &job_name).await? {
        if is_job_succeeded(&job) {
            return handle_backup_job_succeeded(&ctx, &current_backup, dest, &job_name, status)
                .await;
        }
        if is_job_failed(&job) {
            let raw_term = ctx
                .api
                .get_job_termination_message(&ctx.ns, &job_name)
                .await?;
            let msg = parse_termination_summary(raw_term.as_deref())
                .and_then(|s| s.message)
                .or_else(|| job_failure_reason(&job))
                .unwrap_or_else(|| format!("Backup job '{job_name}' failed"));
            return fail_backup(&ctx, &current_backup, status, "BackupFailed", msg).await;
        }

        if status.phase != BackupPhase::Running || status.job_name.is_none() {
            status.phase = BackupPhase::Running;
            status.job_name = Some(job_name);
            status
                .started_at
                .get_or_insert_with(|| ctx.now.to_rfc3339());
            ctx.api
                .update_backup_status(&current_backup, status)
                .await?;
        }
        return Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL));
    }

    let cluster_image = cluster
        .status
        .as_ref()
        .and_then(|s| s.current_image.clone())
        .unwrap_or_else(|| cluster.spec.image.resolved_image());
    let job = build_backup_job(&cluster, &current_backup, dest, &tools_image, &job_name);
    ctx.api.create_job(&ctx.ns, &job).await?;

    status.phase = BackupPhase::Running;
    status.job_name = Some(job_name.clone());
    status.cluster_image = Some(cluster_image);
    status
        .started_at
        .get_or_insert_with(|| ctx.now.to_rfc3339());
    status.message = Some(format!("Backup job '{job_name}' running"));
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_COMPLETED,
            "False",
            "Running",
            format!("Backup job '{job_name}' is running"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "BackupJobCreated",
                "CreateBackupJob",
                format!("Created backup Job '{job_name}'"),
            ),
        )
        .await?;
    ctx.api
        .update_backup_status(&current_backup, status)
        .await?;
    Ok(ReconcileDecision::RequeueAfter(REQUEUE_POLL))
}

async fn ensure_cleanup_finalizer(
    ctx: &BackupCtx<'_>,
    backup: &AgiStackBackup,
) -> Result<AgiStackBackup, ControllerError> {
    let mut finalizers = backup.metadata.finalizers.clone().unwrap_or_default();
    if finalizers.iter().any(|f| f == BACKUP_CLEANUP_FINALIZER) {
        return Ok(backup.clone());
    }
    finalizers.push(BACKUP_CLEANUP_FINALIZER.to_string());
    ctx.api
        .patch_backup_finalizers(&ctx.ns, &ctx.name, finalizers)
        .await
}

async fn reconcile_backup_deletion(
    ctx: &BackupCtx<'_>,
    backup: &AgiStackBackup,
) -> Result<ReconcileDecision, ControllerError> {
    let finalizers = backup.metadata.finalizers.clone().unwrap_or_default();
    if !finalizers.iter().any(|f| f == BACKUP_CLEANUP_FINALIZER) {
        return Ok(ReconcileDecision::AwaitChange);
    }

    let may_have_remote_objects = backup
        .status
        .as_ref()
        .is_some_and(|s| s.job_name.is_some() || s.manifest_key.is_some());

    if backup.spec.delete_remote_on_delete && may_have_remote_objects {
        let resolved_dest = match backup.spec.destination.clone() {
            Some(dest) => Some(dest),
            None => ctx
                .api
                .get_cluster(&ctx.ns, backup.spec.cluster_ref.trim())
                .await?
                .and_then(|c| c.spec.backup.map(|b| b.destination)),
        };

        if let Some(dest) = resolved_dest {
            match resolve_cleanup_prefix(backup, &dest, &ctx.name) {
                Ok(prefix) => match ctx
                    .api
                    .delete_remote_backup_prefix(&ctx.ns, &dest, &prefix)
                    .await
                {
                    Ok(deleted_count) => {
                        ctx.api
                            .emit_event(
                                &ctx.obj_ref,
                                K8sEventSpec::normal(
                                    "RemoteBackupDeleted",
                                    "CleanupRemoteBackup",
                                    format!(
                                        "Deleted {deleted_count} remote S3 object(s) under '{prefix}'"
                                    ),
                                ),
                            )
                            .await?;
                    }
                    Err(ControllerError::Validation(msg)) => {
                        ctx.api
                            .emit_event(
                                &ctx.obj_ref,
                                K8sEventSpec::warning(
                                    "RemoteCleanupSkipped",
                                    "CleanupRemoteBackup",
                                    format!("Skipping invalid remote cleanup prefix: {msg}"),
                                ),
                            )
                            .await?;
                    }
                    Err(err) => {
                        ctx.api
                            .emit_event(
                                &ctx.obj_ref,
                                K8sEventSpec::warning(
                                    "RemoteCleanupFailed",
                                    "CleanupRemoteBackup",
                                    format!("Remote S3 cleanup failed; retaining finalizer: {err}"),
                                ),
                            )
                            .await?;
                        return Err(err);
                    }
                },
                Err(err) => {
                    ctx.api
                        .emit_event(
                            &ctx.obj_ref,
                            K8sEventSpec::warning(
                                "RemoteCleanupSkipped",
                                "CleanupRemoteBackup",
                                format!("Skipping remote S3 cleanup due to invalid prefix: {err}"),
                            ),
                        )
                        .await?;
                }
            }
        } else {
            ctx.api
                .emit_event(
                    &ctx.obj_ref,
                    K8sEventSpec::warning(
                        "RemoteCleanupSkipped",
                        "CleanupRemoteBackup",
                        "Could not resolve S3 backup destination on deletion; removing finalizer",
                    ),
                )
                .await?;
        }
    }

    let remaining: Vec<String> = finalizers
        .into_iter()
        .filter(|f| f != BACKUP_CLEANUP_FINALIZER)
        .collect();
    ctx.api
        .patch_backup_finalizers(&ctx.ns, &ctx.name, remaining)
        .await?;
    Ok(ReconcileDecision::AwaitChange)
}

fn resolve_cleanup_prefix(
    backup: &AgiStackBackup,
    dest: &S3BackupDestination,
    backup_name: &str,
) -> Result<String, ControllerError> {
    if let Some(mk) = backup
        .status
        .as_ref()
        .and_then(|s| s.manifest_key.as_deref())
    {
        if let Some(parent) = object_parent_prefix(mk) {
            if let Ok(validated) = validate_remote_cleanup_prefix(dest, parent) {
                return Ok(validated);
            }
        }
    }
    let root = backup_root_prefix(dest.prefix.as_deref(), backup_name)
        .map_err(ControllerError::Validation)?;
    validate_remote_cleanup_prefix(dest, &root)
}

async fn handle_backup_job_succeeded(
    ctx: &BackupCtx<'_>,
    backup: &AgiStackBackup,
    dest: &S3BackupDestination,
    job_name: &str,
    mut status: AgiStackBackupStatus,
) -> Result<ReconcileDecision, ControllerError> {
    let raw_term = ctx
        .api
        .get_job_termination_message(&ctx.ns, job_name)
        .await?;

    if let Some(summary) = parse_termination_summary(raw_term.as_deref()) {
        if !summary.ok {
            let msg = summary
                .message
                .unwrap_or_else(|| "Backup runner reported ok=false".to_string());
            return fail_backup(ctx, backup, status, "BackupFailed", msg).await;
        }
        status.manifest_key = summary.manifest_key;
        status.postgres_dump_sha256 = summary.postgres_dump_sha256;
        status.postgres_dump_bytes = summary.postgres_dump_bytes;
        status.s3_object_count = summary.s3_object_count;
        status.vault_key_fingerprint = summary.vault_key_fingerprint;
        if let Some(img) = summary.cluster_image {
            status.cluster_image = Some(img);
        }
        status.message = summary
            .message
            .or_else(|| Some("Backup completed".to_string()));
    } else {
        let root = backup_root_prefix(dest.prefix.as_deref(), &ctx.name)
            .map_err(ControllerError::Validation)?;
        status.manifest_key = Some(format!("{root}/manifest.json"));
        status.message = Some("Backup job succeeded (termination summary unavailable)".to_string());
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::warning(
                    "TerminationSummaryUnavailable",
                    "ParseTerminationLog",
                    "Backup job succeeded without a parseable TerminationSummary; inferred manifestKey",
                ),
            )
            .await?;
    }

    status.phase = BackupPhase::Succeeded;
    status.completed_at = Some(ctx.now.to_rfc3339());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_COMPLETED,
            "True",
            "Succeeded",
            status.message.as_deref().unwrap_or("Backup succeeded"),
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::normal(
                "BackupSucceeded",
                "CompleteBackup",
                format!(
                    "Backup succeeded (manifest: {})",
                    status.manifest_key.as_deref().unwrap_or("unknown")
                ),
            ),
        )
        .await?;
    ctx.api.update_backup_status(backup, status).await?;
    Ok(ReconcileDecision::AwaitChange)
}

async fn fail_backup(
    ctx: &BackupCtx<'_>,
    backup: &AgiStackBackup,
    mut status: AgiStackBackupStatus,
    reason: &str,
    message: String,
) -> Result<ReconcileDecision, ControllerError> {
    status.phase = BackupPhase::Failed;
    status.completed_at = Some(ctx.now.to_rfc3339());
    status.message = Some(message.clone());
    upsert_condition(
        &mut status.conditions,
        condition_at(
            CONDITION_COMPLETED,
            "False",
            reason,
            &message,
            ctx.gen,
            ctx.now,
        ),
    );
    ctx.api
        .emit_event(
            &ctx.obj_ref,
            K8sEventSpec::warning(reason, "Backup", message),
        )
        .await?;
    ctx.api.update_backup_status(backup, status).await?;
    Ok(ReconcileDecision::AwaitChange)
}
