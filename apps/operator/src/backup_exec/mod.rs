//! Deterministic backup and restore execution engine (`backup-exec` and `restore-exec`).

pub mod env;
pub mod manifest;
pub mod pg_compat;
pub mod pg_tools;
pub mod s3_sync;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_boundaries;
#[cfg(test)]
mod tests_connector;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agistack_storage_s3::{connect_with_config, S3Config};
use async_trait::async_trait;
use chrono::Utc;
use tempfile::TempDir;

use crate::builders::{
    ENV_BACKUP_ID, ENV_BACKUP_S3_ACCESS_KEY, ENV_BACKUP_S3_SECRET_KEY, ENV_BACKUP_S3_SESSION_TOKEN,
    ENV_DATABASE_URL, ENV_RESTORE_MANIFEST_KEY, ENV_RESTORE_VALIDATE_ONLY,
    ENV_SOURCE_S3_ACCESS_KEY, ENV_SOURCE_S3_SECRET_KEY, ENV_SOURCE_S3_SESSION_TOKEN,
    ENV_TERMINATION_LOG_PATH, ENV_VAULT_MASTER_KEY, TERMINATION_LOG_PATH,
};

pub use crate::crd::validate_disjoint_s3_prefixes;
pub use env::{BackupExecEnv, RestoreExecEnv};
pub use manifest::{
    compute_vault_key_fingerprint, is_valid_sha256_hex, redact_secrets, sha256_bytes_hex,
    sha256_file_hex, validate_relative_object_key, verify_vault_key_fingerprint,
    write_termination_summary, BackupManifest, BackupS3Object, TerminationSummary,
    MAX_TERMINATION_SUMMARY_BYTES,
};
pub use pg_compat::{
    filter_sql_stream_for_server, needs_legacy_server_sql_filter, parse_pg_tool_major_version,
    parse_server_version_num, PgSqlCompatFilter,
};
pub use pg_tools::{filter_pg_restore_toc, PgConnectionConfig, PgToolRunner, SystemPgTools};
pub use s3_sync::{
    backup_root_prefix, backup_s3_objects, ensure_key_under_prefix, normalize_s3_prefix,
    object_parent_prefix, restore_s3_objects, validate_backup_s3_prefixes,
    validate_restore_purge_safety, verify_backup_s3_objects, ObjectTransferStore, S3RestoreOutcome,
    S3RestoreParams, S3TransferAdapter, TransferLimits, DEFAULT_TRANSFER_MAX_DUMP_BYTES,
    DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
};

/// Clone an [`S3Config`] for strictly read-only operations (`ensure_bucket = false`) so
/// connecting performs `HeadBucket` rather than a mutating `CreateBucket` API call.
pub fn read_only_s3_config(cfg: &S3Config) -> S3Config {
    let mut ro = cfg.clone();
    ro.ensure_bucket = false;
    ro
}

/// Abstraction for establishing [`ObjectTransferStore`] connections from [`S3Config`].
///
/// Enables deferring target S3 connections until Phase 2 of restore and verifying read-only
/// `ensure_bucket` flags deterministically in unit tests.
#[async_trait]
pub trait ObjectStoreConnector: Send + Sync {
    async fn connect(&self, cfg: &S3Config) -> Result<Arc<dyn ObjectTransferStore>, String>;

    async fn connect_with_limits(
        &self,
        cfg: &S3Config,
        _limits: TransferLimits,
    ) -> Result<Arc<dyn ObjectTransferStore>, String> {
        self.connect(cfg).await
    }
}

/// Production [`ObjectStoreConnector`] backed by `agistack_storage_s3::connect_with_config`.
#[derive(Clone, Copy, Debug, Default)]
pub struct S3StoreConnector;

#[async_trait]
impl ObjectStoreConnector for S3StoreConnector {
    async fn connect(&self, cfg: &S3Config) -> Result<Arc<dyn ObjectTransferStore>, String> {
        self.connect_with_limits(cfg, TransferLimits::default())
            .await
    }

    async fn connect_with_limits(
        &self,
        cfg: &S3Config,
        limits: TransferLimits,
    ) -> Result<Arc<dyn ObjectTransferStore>, String> {
        let store = connect_with_config(cfg)
            .await
            .map_err(|err| format!("{err}"))?;
        Ok(Arc::new(S3TransferAdapter::with_limits(store, limits)))
    }
}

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

fn collect_raw_env_secrets<F: Fn(&str) -> Option<String>>(lookup: &F) -> Vec<String> {
    let mut secrets = Vec::new();
    for key in [
        ENV_DATABASE_URL,
        ENV_VAULT_MASTER_KEY,
        ENV_SOURCE_S3_ACCESS_KEY,
        ENV_SOURCE_S3_SECRET_KEY,
        ENV_SOURCE_S3_SESSION_TOKEN,
        ENV_BACKUP_S3_ACCESS_KEY,
        ENV_BACKUP_S3_SECRET_KEY,
        ENV_BACKUP_S3_SESSION_TOKEN,
    ] {
        if let Some(val) = lookup(key).filter(|s| !s.trim().is_empty()) {
            if key == ENV_DATABASE_URL {
                if let Ok(conn) = PgConnectionConfig::parse_database_url(&val) {
                    if let Some(ref pw) = conn.password {
                        secrets.push(pw.clone());
                    }
                } else if let Ok(parsed) = url::Url::parse(val.trim()) {
                    if let Some(pw) = parsed.password() {
                        secrets.push(pw.to_string());
                    }
                }
            }
            secrets.push(val);
        }
    }
    secrets
}

/// Record a compact redacted failure [`TerminationSummary`] when CLI env parsing or validation
/// fails prior to invoking [`run_backup_exec`] or [`run_restore_exec`].
pub fn record_env_failure_from_lookup<F>(
    lookup: F,
    operation: &str,
    validate_only: Option<bool>,
    raw_error: &str,
) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let secrets = collect_raw_env_secrets(&lookup);
    let redacted = redact_with_strings(raw_error, &secrets);
    let term_path = lookup(ENV_TERMINATION_LOG_PATH)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TERMINATION_LOG_PATH));
    let backup_id = if operation == "backup" {
        lookup(ENV_BACKUP_ID)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    let manifest_key = if operation != "backup" {
        lookup(ENV_RESTORE_MANIFEST_KEY)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    } else {
        None
    };
    record_failure_summary(
        &term_path,
        operation,
        backup_id,
        manifest_key,
        validate_only,
        &redacted,
    );
    redacted
}

/// Load and validate [`BackupExecEnv`] from `lookup`, writing a redacted failure
/// [`TerminationSummary`] to `AGISTACK_TERMINATION_LOG_PATH` on parse/validation error.
pub fn load_backup_env_from_lookup<F>(lookup: F) -> Result<BackupExecEnv, String>
where
    F: Fn(&str) -> Option<String>,
{
    BackupExecEnv::from_lookup(&lookup)
        .map_err(|err| record_env_failure_from_lookup(&lookup, "backup", None, &err))
}

/// Load and validate [`RestoreExecEnv`] from `lookup`, writing a redacted failure
/// [`TerminationSummary`] to `AGISTACK_TERMINATION_LOG_PATH` on parse/validation error.
pub fn load_restore_env_from_lookup<F>(
    lookup: F,
    cli_validate_only: bool,
) -> Result<RestoreExecEnv, String>
where
    F: Fn(&str) -> Option<String>,
{
    let effective_validate_only = cli_validate_only
        || lookup(ENV_RESTORE_VALIDATE_ONLY)
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
            .unwrap_or(false);
    let op = if effective_validate_only {
        "restore-validate"
    } else {
        "restore"
    };
    RestoreExecEnv::from_lookup(&lookup, cli_validate_only).map_err(|err| {
        record_env_failure_from_lookup(&lookup, op, Some(effective_validate_only), &err)
    })
}

/// Execute a backup using real `pg_dump` and S3 connections.
pub async fn run_backup_exec(env: BackupExecEnv) -> Result<TerminationSummary, String> {
    run_backup_with_connector(&env, &SystemPgTools::default(), &S3StoreConnector).await
}

/// Execute a backup validation/restore using real `pg_restore` and S3 connections.
pub async fn run_restore_exec(env: RestoreExecEnv) -> Result<TerminationSummary, String> {
    run_restore_with_connector(&env, &SystemPgTools::default(), &S3StoreConnector).await
}

async fn run_backup_with_connector_inner(
    env: &BackupExecEnv,
    pg_runner: &dyn PgToolRunner,
    connector: &dyn ObjectStoreConnector,
) -> Result<TerminationSummary, String> {
    env.validate()?;
    let limits = env.transfer_limits();
    let backup_store = connector
        .connect_with_limits(&env.backup_s3, limits)
        .await
        .map_err(|err| format!("failed to connect to backup S3 bucket: {err}"))?;
    let source_store = if env.include_s3_artifacts {
        let src_cfg = env.source_s3.as_ref().ok_or_else(|| {
            "source S3 configuration is required when includeS3Artifacts is true".to_string()
        })?;
        // Backup only reads from source_s3; never issue a mutating CreateBucket on source.
        let ro_src = read_only_s3_config(src_cfg);
        let store = connector
            .connect_with_limits(&ro_src, limits)
            .await
            .map_err(|err| format!("failed to connect to source S3 bucket: {err}"))?;
        Some(store)
    } else {
        None
    };

    run_backup_inner(
        env,
        pg_runner,
        source_store.as_deref(),
        backup_store.as_ref(),
    )
    .await
}

/// Execute backup workflow against an injected PostgreSQL runner and S3 store connector.
pub async fn run_backup_with_connector(
    env: &BackupExecEnv,
    pg_runner: &dyn PgToolRunner,
    connector: &dyn ObjectStoreConnector,
) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    match run_backup_with_connector_inner(env, pg_runner, connector).await {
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
    let effective_max_dump_bytes = env.max_dump_bytes.min(backup_store.max_dump_bytes());
    if postgres_dump_bytes > effective_max_dump_bytes {
        return Err(format!(
            "PostgreSQL dump size {postgres_dump_bytes} bytes exceeds backup/restore limit ({effective_max_dump_bytes} bytes); refusing to publish unrestorable backup (raise AGISTACK_BACKUP_MAX_DUMP_BYTES on both backup and restore if larger dumps are required)"
        ));
    }
    let postgres_dump_key = format!("{backup_root}/postgres.dump");
    backup_store
        .put_file(
            &postgres_dump_key,
            &dump_path,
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

/// Execute backup workflow against injected PostgreSQL and S3 adapters (used by tests).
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

enum RestoreSourceStore<'a> {
    Preconnected(Option<&'a dyn ObjectTransferStore>),
    Deferred(&'a dyn ObjectStoreConnector),
}

async fn run_restore_with_connector_inner(
    env: &RestoreExecEnv,
    pg_runner: &dyn PgToolRunner,
    connector: &dyn ObjectStoreConnector,
) -> Result<TerminationSummary, String> {
    env.validate()?;
    let limits = env.transfer_limits();
    // Restore only reads from backup_s3; never issue a mutating CreateBucket on backup bucket.
    let ro_backup = read_only_s3_config(&env.backup_s3);
    let backup_store = connector
        .connect_with_limits(&ro_backup, limits)
        .await
        .map_err(|err| format!("failed to connect to backup S3 bucket: {err}"))?;
    run_restore_inner(
        env,
        pg_runner,
        RestoreSourceStore::Deferred(connector),
        backup_store.as_ref(),
    )
    .await
}

/// Execute restore/validate workflow against an injected PostgreSQL runner and S3 connector.
///
/// Connects `backup_s3` strictly read-only (`ensure_bucket = false`) and defers connecting
/// target `source_s3` until Phase 2 (after all Phase 1 integrity checks pass and never in
/// `--validate-only` mode).
pub async fn run_restore_with_connector(
    env: &RestoreExecEnv,
    pg_runner: &dyn PgToolRunner,
    connector: &dyn ObjectStoreConnector,
) -> Result<TerminationSummary, String> {
    let secrets = env.secret_values();
    let op = if env.validate_only {
        "restore-validate"
    } else {
        "restore"
    };
    match run_restore_with_connector_inner(env, pg_runner, connector).await {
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

async fn run_restore_inner(
    env: &RestoreExecEnv,
    pg_runner: &dyn PgToolRunner,
    source_store: RestoreSourceStore<'_>,
    backup_store: &dyn ObjectTransferStore,
) -> Result<TerminationSummary, String> {
    env.validate()?;
    let pg_conn = PgConnectionConfig::parse_database_url(&env.database_url)?;
    let target_vault_fp = match env.vault_master_key.as_deref() {
        Some(raw) => Some(compute_vault_key_fingerprint(raw)?),
        None => None,
    };

    // Phase 1: Download & validate manifest, vault fingerprint, purge guards, and ALL SHA-256
    // checksums BEFORE connecting target S3 or mutating PostgreSQL / S3.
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

    let effective_max_dump_bytes = env.max_dump_bytes.min(backup_store.max_dump_bytes());
    if manifest.postgres_dump_bytes > effective_max_dump_bytes {
        return Err(format!(
            "backup PostgreSQL dump '{}' declares {} bytes, exceeding restore limit ({effective_max_dump_bytes} bytes); raise AGISTACK_BACKUP_MAX_DUMP_BYTES to restore",
            manifest.postgres_dump_key, manifest.postgres_dump_bytes
        ));
    }

    let scratch = create_private_scratch_dir(&env.scratch_dir, "agistack-restore-")?;
    let dump_path = scratch.path().join("postgres.dump");
    let downloaded_bytes = backup_store
        .get_file(&manifest.postgres_dump_key, &dump_path)
        .await?
        .ok_or_else(|| {
            format!(
                "backup PostgreSQL dump '{}' is missing",
                manifest.postgres_dump_key
            )
        })?;
    if downloaded_bytes != manifest.postgres_dump_bytes {
        return Err(format!(
            "checksum size mismatch for '{}': expected {} bytes, got {downloaded_bytes}",
            manifest.postgres_dump_key, manifest.postgres_dump_bytes
        ));
    }
    let (actual_dump_sha, actual_dump_bytes) = sha256_file_hex(&dump_path)?;
    if actual_dump_bytes != manifest.postgres_dump_bytes {
        return Err(format!(
            "checksum size mismatch for '{}': expected {} bytes, got {actual_dump_bytes}",
            manifest.postgres_dump_key, manifest.postgres_dump_bytes
        ));
    }
    if !actual_dump_sha.eq_ignore_ascii_case(&manifest.postgres_dump_sha256) {
        return Err(format!(
            "SHA-256 checksum mismatch for '{}': expected {}, got {actual_dump_sha}",
            manifest.postgres_dump_key, manifest.postgres_dump_sha256
        ));
    }

    if env.restore_s3_artifacts {
        let effective_max_object_bytes =
            env.max_object_bytes.min(backup_store.max_object_bytes()) as u64;
        for obj in &manifest.s3_objects {
            if obj.bytes > effective_max_object_bytes {
                return Err(format!(
                    "backup S3 object '{}' declares {} bytes, exceeding restore limit ({effective_max_object_bytes} bytes); raise AGISTACK_BACKUP_MAX_OBJECT_BYTES to restore",
                    obj.backup_key, obj.bytes
                ));
            }
        }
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

    // Phase 2: All integrity & safety checks passed -> restore PostgreSQL from verified scratch file,
    // then connect & restore S3.
    pg_runner
        .restore(&pg_conn, &dump_path, scratch.path())
        .await?;

    let s3_outcome = if env.restore_s3_artifacts {
        let src_cfg = env.source_s3.as_ref().ok_or_else(|| {
            "source S3 configuration is required when restoreS3Artifacts is true".to_string()
        })?;
        let deferred_store;
        let src_store: &dyn ObjectTransferStore = match source_store {
            RestoreSourceStore::Preconnected(Some(store)) => store,
            RestoreSourceStore::Preconnected(None) => {
                return Err(
                    "source S3 transfer store is required when restoreS3Artifacts is true"
                        .to_string(),
                );
            }
            RestoreSourceStore::Deferred(connector) => {
                deferred_store = connector
                    .connect_with_limits(src_cfg, env.transfer_limits())
                    .await
                    .map_err(|err| format!("failed to connect to source S3 bucket: {err}"))?;
                deferred_store.as_ref()
            }
        };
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

/// Execute restore/validate workflow against injected PostgreSQL and S3 adapters (used by tests).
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
    match run_restore_inner(
        env,
        pg_runner,
        RestoreSourceStore::Preconnected(source_store),
        backup_store,
    )
    .await
    {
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
