//! Deterministic backup and restore execution engine (`backup-exec` and `restore-exec`).

pub mod env;
pub mod manifest;
pub mod pg_tools;
pub mod s3_sync;
#[cfg(test)]
mod tests;

use std::fs;
use std::path::Path;

use agistack_storage_s3::connect_with_config;
use chrono::Utc;
use tempfile::TempDir;

use crate::builders::TERMINATION_LOG_PATH;

pub use crate::crd::validate_disjoint_s3_prefixes;
pub use env::{BackupExecEnv, RestoreExecEnv};
pub use manifest::{
    compute_vault_key_fingerprint, is_valid_sha256_hex, redact_secrets, sha256_bytes_hex,
    sha256_file_hex, validate_relative_object_key, verify_vault_key_fingerprint,
    write_termination_summary, BackupManifest, BackupS3Object, TerminationSummary,
    MAX_TERMINATION_SUMMARY_BYTES,
};
pub use pg_tools::{filter_pg_restore_toc, PgConnectionConfig, PgToolRunner, SystemPgTools};
pub use s3_sync::{
    backup_root_prefix, backup_s3_objects, ensure_key_under_prefix, normalize_s3_prefix,
    object_parent_prefix, restore_s3_objects, validate_backup_s3_prefixes,
    validate_restore_purge_safety, verify_backup_s3_objects, ObjectTransferStore, S3RestoreOutcome,
    S3RestoreParams, S3TransferAdapter, DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
};

fn create_private_scratch_dir(base_dir: &Path, prefix: &str) -> Result<TempDir, String> {
    fs::create_dir_all(base_dir).map_err(|err| {
        format!(
            "failed to create scratch base directory '{}': {err}",
            base_dir.display()
        )
    })?;
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base_dir)
        .map_err(|err| {
            format!(
                "failed to create scratch working directory in '{}': {err}",
                base_dir.display()
            )
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))
            .map_err(|err| format!("failed to secure scratch working directory: {err}"))?;
    }
    Ok(dir)
}

fn record_termination_summary(path: &Path, summary: &TerminationSummary) -> Result<(), String> {
    match write_termination_summary(path, summary) {
        Ok(()) => Ok(()),
        Err(err) if path == Path::new(TERMINATION_LOG_PATH) => {
            tracing::warn!(error = %err, "default termination log path unavailable; continuing");
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn record_failure_summary(
    path: &Path,
    operation: &str,
    backup_id: Option<String>,
    manifest_key: Option<String>,
    validate_only: Option<bool>,
    redacted_error: &str,
) {
    let summary = TerminationSummary {
        operation: operation.to_string(),
        ok: false,
        backup_id,
        manifest_key,
        postgres_dump_sha256: None,
        postgres_dump_bytes: None,
        s3_object_count: None,
        s3_purged_count: None,
        vault_key_fingerprint: None,
        cluster_image: None,
        validate_only,
        message: Some(redacted_error.to_string()),
    };
    if let Err(err) = write_termination_summary(path, &summary) {
        tracing::warn!(error = %err, "failed to write failure termination summary");
    }
}

fn redact_with_strings(text: &str, secrets: &[String]) -> String {
    let refs: Vec<&str> = secrets.iter().map(String::as_str).collect();
    redact_secrets(text, &refs)
}

/// Execute a backup using real `pg_dump` and S3 connections.
pub async fn run_backup_exec(env: BackupExecEnv) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    if let Err(err) = env.validate() {
        let redacted = redact_with_strings(&err, &secrets);
        record_failure_summary(
            &env.termination_log_path,
            "backup",
            Some(env.backup_id.clone()),
            None,
            None,
            &redacted,
        );
        return Err(redacted);
    }

    let backup_store = match connect_with_config(&env.backup_s3).await {
        Ok(store) => S3TransferAdapter::new(store),
        Err(err) => {
            let redacted = redact_with_strings(
                &format!("failed to connect to backup S3 bucket: {err}"),
                &secrets,
            );
            record_failure_summary(
                &env.termination_log_path,
                "backup",
                Some(env.backup_id.clone()),
                None,
                None,
                &redacted,
            );
            return Err(redacted);
        }
    };
    let source_store = if env.include_s3_artifacts {
        let Some(ref src_cfg) = env.source_s3 else {
            let msg = "source S3 configuration is required when includeS3Artifacts is true";
            record_failure_summary(
                &env.termination_log_path,
                "backup",
                Some(env.backup_id.clone()),
                None,
                None,
                msg,
            );
            return Err(msg.to_string());
        };
        match connect_with_config(src_cfg).await {
            Ok(store) => Some(S3TransferAdapter::new(store)),
            Err(err) => {
                let redacted = redact_with_strings(
                    &format!("failed to connect to source S3 bucket: {err}"),
                    &secrets,
                );
                record_failure_summary(
                    &env.termination_log_path,
                    "backup",
                    Some(env.backup_id.clone()),
                    None,
                    None,
                    &redacted,
                );
                return Err(redacted);
            }
        }
    } else {
        None
    };

    let pg = SystemPgTools::default();
    run_backup_with_deps(
        &env,
        &pg,
        source_store.as_ref().map(|s| s as &dyn ObjectTransferStore),
        &backup_store,
    )
    .await
}

/// Execute a backup validation/restore using real `pg_restore` and S3 connections.
pub async fn run_restore_exec(env: RestoreExecEnv) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    let op = if env.validate_only {
        "restore-validate"
    } else {
        "restore"
    };
    if let Err(err) = env.validate() {
        let redacted = redact_with_strings(&err, &secrets);
        record_failure_summary(
            &env.termination_log_path,
            op,
            None,
            Some(env.manifest_key.clone()),
            Some(env.validate_only),
            &redacted,
        );
        return Err(redacted);
    }

    let backup_store = match connect_with_config(&env.backup_s3).await {
        Ok(store) => S3TransferAdapter::new(store),
        Err(err) => {
            let redacted = redact_with_strings(
                &format!("failed to connect to backup S3 bucket: {err}"),
                &secrets,
            );
            record_failure_summary(
                &env.termination_log_path,
                op,
                None,
                Some(env.manifest_key.clone()),
                Some(env.validate_only),
                &redacted,
            );
            return Err(redacted);
        }
    };
    let source_store = if env.restore_s3_artifacts && !env.validate_only {
        let Some(ref src_cfg) = env.source_s3 else {
            let msg = "source S3 configuration is required when restoreS3Artifacts is true";
            record_failure_summary(
                &env.termination_log_path,
                op,
                None,
                Some(env.manifest_key.clone()),
                Some(env.validate_only),
                msg,
            );
            return Err(msg.to_string());
        };
        match connect_with_config(src_cfg).await {
            Ok(store) => Some(S3TransferAdapter::new(store)),
            Err(err) => {
                let redacted = redact_with_strings(
                    &format!("failed to connect to source S3 bucket: {err}"),
                    &secrets,
                );
                record_failure_summary(
                    &env.termination_log_path,
                    op,
                    None,
                    Some(env.manifest_key.clone()),
                    Some(env.validate_only),
                    &redacted,
                );
                return Err(redacted);
            }
        }
    } else {
        None
    };

    let pg = SystemPgTools::default();
    run_restore_with_deps(
        &env,
        &pg,
        source_store.as_ref().map(|s| s as &dyn ObjectTransferStore),
        &backup_store,
    )
    .await
}

async fn run_backup_inner(
    env: &BackupExecEnv,
    pg_runner: &dyn PgToolRunner,
    source_store: Option<&dyn ObjectTransferStore>,
    backup_store: &dyn ObjectTransferStore,
) -> Result<TerminationSummary, String> {
    env.validate()?;
    let pg_conn = PgConnectionConfig::parse_database_url(&env.database_url)?;
    let vault_key_fingerprint = match env.vault_master_key.as_deref() {
        Some(raw) => Some(compute_vault_key_fingerprint(raw)?),
        None => None,
    };
    let backup_root = backup_root_prefix(env.backup_s3.key_prefix.as_deref(), &env.backup_id)?;
    let scratch = create_private_scratch_dir(&env.scratch_dir, "agistack-backup-")?;
    let dump_path = scratch.path().join("postgres.dump");

    pg_runner.dump(&pg_conn, &dump_path, scratch.path()).await?;
    let (postgres_dump_sha256, postgres_dump_bytes) = sha256_file_hex(&dump_path)?;
    if postgres_dump_bytes == 0 {
        return Err("pg_dump produced an empty 0-byte dump file".into());
    }
    let dump_bytes = fs::read(&dump_path)
        .map_err(|err| format!("failed to read PostgreSQL dump file for upload: {err}"))?;
    let postgres_dump_key = format!("{backup_root}/postgres.dump");
    backup_store
        .put_bytes(
            &postgres_dump_key,
            dump_bytes,
            Some("application/octet-stream"),
        )
        .await?;

    let s3_source_prefix = match env.source_s3.as_ref() {
        Some(src) => normalize_s3_prefix(src.key_prefix.as_deref())?,
        None => None,
    };
    let s3_objects = if env.include_s3_artifacts {
        let src_store = source_store.ok_or_else(|| {
            "source S3 transfer store is required when includeS3Artifacts is true".to_string()
        })?;
        backup_s3_objects(
            src_store,
            backup_store,
            s3_source_prefix.as_deref(),
            &backup_root,
        )
        .await?
    } else {
        Vec::new()
    };

    let manifest = BackupManifest {
        backup_id: env.backup_id.clone(),
        cluster_name: env.cluster_name.clone(),
        cluster_namespace: env.cluster_namespace.clone(),
        agistack_image: env.cluster_image.clone(),
        created_at: Utc::now().to_rfc3339(),
        postgres_dump_key,
        postgres_dump_sha256: postgres_dump_sha256.clone(),
        postgres_dump_bytes,
        s3_source_prefix,
        s3_objects,
        vault_key_fingerprint: vault_key_fingerprint.clone(),
    };
    manifest.validate_structure()?;

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| format!("failed to serialize backup manifest: {err}"))?;
    let manifest_key = format!("{backup_root}/manifest.json");
    backup_store
        .put_bytes(&manifest_key, manifest_bytes, Some("application/json"))
        .await?;

    Ok(TerminationSummary {
        operation: "backup".to_string(),
        ok: true,
        backup_id: Some(env.backup_id.clone()),
        manifest_key: Some(manifest_key),
        postgres_dump_sha256: Some(postgres_dump_sha256),
        postgres_dump_bytes: Some(postgres_dump_bytes),
        s3_object_count: Some(manifest.s3_objects.len() as u64),
        s3_purged_count: None,
        vault_key_fingerprint,
        cluster_image: Some(env.cluster_image.clone()),
        validate_only: None,
        message: Some("backup completed".to_string()),
    })
}

/// Execute backup workflow against injected PostgreSQL and S3 adapters (used by production & tests).
pub async fn run_backup_with_deps(
    env: &BackupExecEnv,
    pg_runner: &dyn PgToolRunner,
    source_store: Option<&dyn ObjectTransferStore>,
    backup_store: &dyn ObjectTransferStore,
) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    match run_backup_inner(env, pg_runner, source_store, backup_store).await {
        Ok(summary) => {
            record_termination_summary(&env.termination_log_path, &summary)?;
            Ok(summary)
        }
        Err(err) => {
            let redacted = redact_with_strings(&err, &secrets);
            record_failure_summary(
                &env.termination_log_path,
                "backup",
                Some(env.backup_id.clone()),
                None,
                None,
                &redacted,
            );
            Err(redacted)
        }
    }
}

async fn run_restore_inner(
    env: &RestoreExecEnv,
    pg_runner: &dyn PgToolRunner,
    source_store: Option<&dyn ObjectTransferStore>,
    backup_store: &dyn ObjectTransferStore,
) -> Result<TerminationSummary, String> {
    env.validate()?;
    let pg_conn = PgConnectionConfig::parse_database_url(&env.database_url)?;
    let target_vault_fp = match env.vault_master_key.as_deref() {
        Some(raw) => Some(compute_vault_key_fingerprint(raw)?),
        None => None,
    };

    // Phase 1: Download & validate manifest, vault fingerprint, purge guards, and ALL SHA-256
    // checksums BEFORE mutating PostgreSQL or target S3.
    let manifest_bytes = backup_store
        .get_bytes(&env.manifest_key)
        .await?
        .ok_or_else(|| format!("backup manifest '{}' not found", env.manifest_key))?;
    let manifest: BackupManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
        format!(
            "failed to parse backup manifest '{}': {err}",
            env.manifest_key
        )
    })?;
    manifest.validate_structure()?;

    ensure_key_under_prefix(
        &manifest.postgres_dump_key,
        env.backup_s3.key_prefix.as_deref(),
        "manifest.postgresDumpKey",
    )?;
    for obj in &manifest.s3_objects {
        ensure_key_under_prefix(
            &obj.backup_key,
            env.backup_s3.key_prefix.as_deref(),
            "manifest.s3Objects[].backupKey",
        )?;
    }

    verify_vault_key_fingerprint(
        manifest.vault_key_fingerprint.as_deref(),
        target_vault_fp.as_deref(),
        env.ignore_vault_key_mismatch,
    )?;

    if env.restore_s3_artifacts {
        let src_cfg = env.source_s3.as_ref().ok_or_else(|| {
            "source S3 configuration is required when restoreS3Artifacts is true".to_string()
        })?;
        validate_restore_purge_safety(
            &src_cfg.bucket,
            src_cfg.key_prefix.as_deref(),
            &env.backup_s3.bucket,
            env.backup_s3.key_prefix.as_deref(),
            &env.manifest_key,
            &manifest,
            env.purge_s3_prefix_before_restore,
        )?;
    }

    let dump_bytes = backup_store
        .get_bytes(&manifest.postgres_dump_key)
        .await?
        .ok_or_else(|| {
            format!(
                "backup PostgreSQL dump '{}' is missing",
                manifest.postgres_dump_key
            )
        })?;
    s3_sync::verify_payload_checksum(
        &manifest.postgres_dump_key,
        &dump_bytes,
        manifest.postgres_dump_bytes,
        &manifest.postgres_dump_sha256,
    )?;

    if env.restore_s3_artifacts {
        verify_backup_s3_objects(backup_store, &manifest.s3_objects).await?;
    }

    if env.validate_only {
        let validated_s3_count = if env.restore_s3_artifacts {
            manifest.s3_objects.len() as u64
        } else {
            0
        };
        return Ok(TerminationSummary {
            operation: "restore-validate".to_string(),
            ok: true,
            backup_id: Some(manifest.backup_id.clone()),
            manifest_key: Some(env.manifest_key.clone()),
            postgres_dump_sha256: Some(manifest.postgres_dump_sha256.clone()),
            postgres_dump_bytes: Some(manifest.postgres_dump_bytes),
            s3_object_count: Some(validated_s3_count),
            s3_purged_count: Some(0),
            vault_key_fingerprint: manifest.vault_key_fingerprint.clone(),
            cluster_image: Some(manifest.agistack_image.clone()),
            validate_only: Some(true),
            message: Some("backup manifest and checksums validated".to_string()),
        });
    }

    // Phase 2: All integrity & safety checks passed -> restore PostgreSQL, then S3.
    let scratch = create_private_scratch_dir(&env.scratch_dir, "agistack-restore-")?;
    let dump_path = scratch.path().join("postgres.dump");
    fs::write(&dump_path, &dump_bytes)
        .map_err(|err| format!("failed to stage verified PostgreSQL dump: {err}"))?;
    drop(dump_bytes);

    pg_runner
        .restore(&pg_conn, &dump_path, scratch.path())
        .await?;

    let s3_outcome = if env.restore_s3_artifacts {
        let src_cfg = env.source_s3.as_ref().ok_or_else(|| {
            "source S3 configuration is required when restoreS3Artifacts is true".to_string()
        })?;
        let src_store = source_store.ok_or_else(|| {
            "source S3 transfer store is required when restoreS3Artifacts is true".to_string()
        })?;
        restore_s3_objects(
            src_store,
            backup_store,
            &S3RestoreParams {
                source_bucket: &src_cfg.bucket,
                source_prefix: src_cfg.key_prefix.as_deref(),
                backup_bucket: &env.backup_s3.bucket,
                backup_prefix: env.backup_s3.key_prefix.as_deref(),
                manifest_key: &env.manifest_key,
                manifest: &manifest,
                purge_before_restore: env.purge_s3_prefix_before_restore,
            },
        )
        .await?
    } else {
        S3RestoreOutcome {
            restored_count: 0,
            purged_count: 0,
        }
    };

    Ok(TerminationSummary {
        operation: "restore".to_string(),
        ok: true,
        backup_id: Some(manifest.backup_id.clone()),
        manifest_key: Some(env.manifest_key.clone()),
        postgres_dump_sha256: Some(manifest.postgres_dump_sha256.clone()),
        postgres_dump_bytes: Some(manifest.postgres_dump_bytes),
        s3_object_count: Some(s3_outcome.restored_count),
        s3_purged_count: Some(s3_outcome.purged_count),
        vault_key_fingerprint: manifest.vault_key_fingerprint.clone(),
        cluster_image: Some(manifest.agistack_image.clone()),
        validate_only: Some(false),
        message: Some("restore completed".to_string()),
    })
}

/// Execute restore/validate workflow against injected PostgreSQL and S3 adapters.
pub async fn run_restore_with_deps(
    env: &RestoreExecEnv,
    pg_runner: &dyn PgToolRunner,
    source_store: Option<&dyn ObjectTransferStore>,
    backup_store: &dyn ObjectTransferStore,
) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    let op = if env.validate_only {
        "restore-validate"
    } else {
        "restore"
    };
    match run_restore_inner(env, pg_runner, source_store, backup_store).await {
        Ok(summary) => {
            record_termination_summary(&env.termination_log_path, &summary)?;
            Ok(summary)
        }
        Err(err) => {
            let redacted = redact_with_strings(&err, &secrets);
            record_failure_summary(
                &env.termination_log_path,
                op,
                None,
                Some(env.manifest_key.clone()),
                Some(env.validate_only),
                &redacted,
            );
            Err(redacted)
        }
    }
}
