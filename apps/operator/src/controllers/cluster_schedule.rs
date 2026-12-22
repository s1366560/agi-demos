//! Cron scheduled backup spawning and retention garbage collection for `AgiStackCluster`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::ResourceExt;

use crate::builders::{
    common_labels, controller_owner_refs, sanitize_k8s_label_value, COMPONENT_BACKUP,
};
use crate::crd::{
    parse_k8s_cron, AgiStackBackup, AgiStackBackupSpec, AgiStackCluster, AgiStackClusterStatus,
    BackupPhase,
};

use super::cluster::ClusterCtx;
use super::{
    jiff_time_to_utc, make_k8s_name, ControllerError, K8sEventSpec, BACKUP_TRIGGER_LABEL,
    BACKUP_TRIGGER_SCHEDULED, CLUSTER_REF_LABEL,
};

pub(crate) async fn reconcile_scheduled_backups(
    ctx: &ClusterCtx<'_>,
    status: &mut AgiStackClusterStatus,
) -> Result<Option<Duration>, ControllerError> {
    let Some(backup_cfg) = ctx.cluster.spec.backup.as_ref() else {
        return Ok(None);
    };
    let cluster_uid = ctx.cluster.metadata.uid.as_deref();
    let existing_backups = ctx.api.list_backups(&ctx.ns).await?;

    let is_owned_scheduled = |b: &AgiStackBackup| -> bool {
        if b.spec.cluster_ref != ctx.name {
            return false;
        }
        let is_sched = b
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(BACKUP_TRIGGER_LABEL))
            .map(String::as_str)
            == Some(BACKUP_TRIGGER_SCHEDULED);
        if !is_sched {
            return false;
        }
        match cluster_uid {
            Some(uid) => b
                .metadata
                .owner_references
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|o| o.uid == uid),
            None => true,
        }
    };

    let mut next_wait: Option<Duration> = None;

    if let Some(ref cron_expr) = backup_cfg.schedule {
        if let Ok(schedule) = parse_k8s_cron(cron_expr) {
            let has_active_scheduled = existing_backups.iter().any(|b| {
                is_owned_scheduled(b)
                    && b.metadata.deletion_timestamp.is_none()
                    && matches!(
                        b.status
                            .as_ref()
                            .map(|s| s.phase)
                            .unwrap_or(BackupPhase::Pending),
                        BackupPhase::Pending | BackupPhase::Running
                    )
            });

            if !has_active_scheduled {
                let anchor = schedule_anchor_time(ctx.cluster, status, ctx.now);
                if let Some(first_due) = schedule.after(&anchor).next() {
                    if first_due <= ctx.now {
                        let mut latest = first_due;
                        for tick in schedule.after(&first_due).take(168) {
                            if tick <= ctx.now {
                                latest = tick;
                            } else {
                                break;
                            }
                        }
                        let slot =
                            if ctx.now.signed_duration_since(latest) > chrono::Duration::days(7) {
                                ctx.now
                            } else {
                                latest
                            };
                        let bk_name = make_k8s_name(
                            &format!("{}-sched-{}", ctx.name, slot.format("%Y%m%d%H%M")),
                            "",
                        );
                        let mut labels = common_labels(ctx.cluster, COMPONENT_BACKUP);
                        labels.insert(
                            BACKUP_TRIGGER_LABEL.to_string(),
                            BACKUP_TRIGGER_SCHEDULED.to_string(),
                        );
                        labels.insert(
                            CLUSTER_REF_LABEL.to_string(),
                            sanitize_k8s_label_value(&ctx.name),
                        );

                        let bk = AgiStackBackup {
                            metadata: ObjectMeta {
                                name: Some(bk_name.clone()),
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
                                delete_remote_on_delete: true,
                                active_deadline_seconds: 3600,
                            },
                            status: None,
                        };
                        ctx.api.create_backup(&ctx.ns, &bk).await?;
                        status.last_scheduled_backup_time = Some(ctx.now.to_rfc3339());
                        ctx.api
                            .emit_event(
                                &ctx.obj_ref,
                                K8sEventSpec::normal(
                                    "ScheduledBackupCreated",
                                    "ScheduleBackup",
                                    format!("Created scheduled AgiStackBackup '{bk_name}'"),
                                ),
                            )
                            .await?;
                    }
                }
            }

            if let Some(next_tick) = schedule.after(&ctx.now).next() {
                if let Ok(wait) = next_tick.signed_duration_since(ctx.now).to_std() {
                    next_wait = Some(wait);
                }
            }
        }
    }

    // Retention GC over completed owned scheduled backups (oldest-first).
    let mut completed: Vec<(DateTime<Utc>, String)> = existing_backups
        .iter()
        .filter(|b| {
            is_owned_scheduled(b)
                && b.metadata.deletion_timestamp.is_none()
                && b.status
                    .as_ref()
                    .is_some_and(|s| s.phase == BackupPhase::Succeeded)
        })
        .map(|b| (backup_timestamp(b, ctx.now), b.name_any()))
        .collect();
    completed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut to_delete = Vec::new();
    let mut survivors = Vec::new();

    if let Some(max_age_days) = backup_cfg.retention.max_age_days {
        let cutoff = ctx.now - chrono::Duration::days(i64::from(max_age_days));
        for entry in completed {
            if entry.0 < cutoff {
                to_delete.push(entry.1);
            } else {
                survivors.push(entry);
            }
        }
    } else {
        survivors = completed;
    }

    let max_keep = usize::try_from(backup_cfg.retention.max_backups.max(0)).unwrap_or(0);
    if survivors.len() > max_keep {
        let excess = survivors.len() - max_keep;
        for (_, bk_name) in survivors.into_iter().take(excess) {
            to_delete.push(bk_name);
        }
    }

    for bk_name in to_delete {
        ctx.api.delete_backup(&ctx.ns, &bk_name).await?;
        ctx.api
            .emit_event(
                &ctx.obj_ref,
                K8sEventSpec::normal(
                    "BackupPrunedByRetention",
                    "PruneBackup",
                    format!("Deleted scheduled AgiStackBackup '{bk_name}' per retention policy"),
                ),
            )
            .await?;
    }

    Ok(next_wait)
}

fn schedule_anchor_time(
    cluster: &AgiStackCluster,
    status: &AgiStackClusterStatus,
    now: DateTime<Utc>,
) -> DateTime<Utc> {
    if let Some(ref ts) = status.last_scheduled_backup_time {
        if let Ok(parsed) = DateTime::parse_from_rfc3339(ts) {
            return parsed.with_timezone(&Utc);
        }
    }
    if let Some(ref ct) = cluster.metadata.creation_timestamp {
        if let Some(parsed) = jiff_time_to_utc(ct) {
            return parsed;
        }
    }
    status
        .conditions
        .iter()
        .filter_map(|c| DateTime::parse_from_rfc3339(&c.last_transition_time).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .min()
        .unwrap_or(now)
}

fn backup_timestamp(backup: &AgiStackBackup, fallback: DateTime<Utc>) -> DateTime<Utc> {
    if let Some(ts) = backup
        .status
        .as_ref()
        .and_then(|s| s.completed_at.as_deref().or(s.started_at.as_deref()))
    {
        if let Ok(parsed) = DateTime::parse_from_rfc3339(ts) {
            return parsed.with_timezone(&Utc);
        }
    }
    if let Some(ref ct) = backup.metadata.creation_timestamp {
        if let Some(parsed) = jiff_time_to_utc(ct) {
            return parsed;
        }
    }
    fallback
}
