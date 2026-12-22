//! Environment configuration parsing and validation for `backup-exec` and `restore-exec`.

use std::fmt;
use std::path::PathBuf;

use agistack_storage_s3::S3Config;

use crate::builders::{
    ENV_BACKUP_ID, ENV_BACKUP_INCLUDE_S3, ENV_BACKUP_S3_ACCESS_KEY, ENV_BACKUP_S3_BUCKET,
    ENV_BACKUP_S3_ENDPOINT, ENV_BACKUP_S3_ENSURE_BUCKET, ENV_BACKUP_S3_FORCE_PATH_STYLE,
    ENV_BACKUP_S3_PREFIX, ENV_BACKUP_S3_REGION, ENV_BACKUP_S3_SECRET_KEY,
    ENV_BACKUP_S3_SESSION_TOKEN, ENV_CLUSTER_IMAGE, ENV_CLUSTER_NAME, ENV_CLUSTER_NAMESPACE,
    ENV_DATABASE_URL, ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH, ENV_RESTORE_MANIFEST_KEY,
    ENV_RESTORE_NAME, ENV_RESTORE_PURGE_S3_PREFIX, ENV_RESTORE_S3_ARTIFACTS,
    ENV_RESTORE_VALIDATE_ONLY, ENV_SCRATCH_DIR, ENV_SOURCE_S3_ACCESS_KEY, ENV_SOURCE_S3_BUCKET,
    ENV_SOURCE_S3_ENDPOINT, ENV_SOURCE_S3_ENSURE_BUCKET, ENV_SOURCE_S3_FORCE_PATH_STYLE,
    ENV_SOURCE_S3_KEY_PREFIX, ENV_SOURCE_S3_REGION, ENV_SOURCE_S3_SECRET_KEY,
    ENV_SOURCE_S3_SESSION_TOKEN, ENV_TERMINATION_LOG_PATH, ENV_VAULT_MASTER_KEY, SCRATCH_TMP_PATH,
    TERMINATION_LOG_PATH,
};

use super::manifest::{compute_vault_key_fingerprint, validate_relative_object_key};
use super::pg_tools::PgConnectionConfig;
use super::s3_sync::{
    backup_root_prefix, ensure_key_under_prefix, normalize_s3_prefix, validate_backup_s3_prefixes,
};

const DEFAULT_S3_REGION: &str = "us-east-1";
pub const ENV_S3_OPERATION_TIMEOUT_MS: &str = "AGISTACK_S3_OPERATION_TIMEOUT_MS";
pub const DEFAULT_BACKUP_S3_OPERATION_TIMEOUT_MS: u64 = 300_000;
const MIN_BACKUP_S3_OPERATION_TIMEOUT_MS: u64 = 1_000;
pub const ENV_BACKUP_MAX_DUMP_BYTES: &str = "AGISTACK_BACKUP_MAX_DUMP_BYTES";
pub const ENV_BACKUP_MAX_OBJECT_BYTES: &str = "AGISTACK_BACKUP_MAX_OBJECT_BYTES";

struct S3EnvKeys<'a> {
    bucket: &'a str,
    endpoint: &'a str,
    region: &'a str,
    prefix: &'a str,
    force_path_style: &'a str,
    ensure_bucket: &'a str,
    access_key: &'a str,
    secret_key: &'a str,
    session_token: &'a str,
}

const SOURCE_S3_ENV_KEYS: S3EnvKeys<'static> = S3EnvKeys {
    bucket: ENV_SOURCE_S3_BUCKET,
    endpoint: ENV_SOURCE_S3_ENDPOINT,
    region: ENV_SOURCE_S3_REGION,
    prefix: ENV_SOURCE_S3_KEY_PREFIX,
    force_path_style: ENV_SOURCE_S3_FORCE_PATH_STYLE,
    ensure_bucket: ENV_SOURCE_S3_ENSURE_BUCKET,
    access_key: ENV_SOURCE_S3_ACCESS_KEY,
    secret_key: ENV_SOURCE_S3_SECRET_KEY,
    session_token: ENV_SOURCE_S3_SESSION_TOKEN,
};

const BACKUP_S3_ENV_KEYS: S3EnvKeys<'static> = S3EnvKeys {
    bucket: ENV_BACKUP_S3_BUCKET,
    endpoint: ENV_BACKUP_S3_ENDPOINT,
    region: ENV_BACKUP_S3_REGION,
    prefix: ENV_BACKUP_S3_PREFIX,
    force_path_style: ENV_BACKUP_S3_FORCE_PATH_STYLE,
    ensure_bucket: ENV_BACKUP_S3_ENSURE_BUCKET,
    access_key: ENV_BACKUP_S3_ACCESS_KEY,
    secret_key: ENV_BACKUP_S3_SECRET_KEY,
    session_token: ENV_BACKUP_S3_SESSION_TOKEN,
};

fn optional_non_empty<F: Fn(&str) -> Option<String>>(lookup: &F, key: &str) -> Option<String> {
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn require_non_empty<F: Fn(&str) -> Option<String>>(
    lookup: &F,
    key: &str,
) -> Result<String, String> {
    optional_non_empty(lookup, key)
        .ok_or_else(|| format!("missing required environment variable {key}"))
}

fn parse_bool_env<F: Fn(&str) -> Option<String>>(
    lookup: &F,
    key: &str,
    default: bool,
) -> Result<bool, String> {
    let Some(raw) = optional_non_empty(lookup, key) else {
        return Ok(default);
    };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "invalid boolean value '{raw}' for environment variable {key}"
        )),
    }
}

fn parse_positive_u64_env<F: Fn(&str) -> Option<String>>(
    lookup: &F,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, String> {
    let Some(raw) = optional_non_empty(lookup, key) else {
        return Ok(default);
    };
    let parsed = raw.parse::<u64>().map_err(|_| {
        format!(
            "invalid positive integer '{raw}' for environment variable {key} (expected >= {min})"
        )
    })?;
    if parsed < min || parsed > max {
        return Err(format!(
            "environment variable {key} must be within {min}..={max} (got {parsed})"
        ));
    }
    Ok(parsed)
}

fn parse_operation_timeout_ms<F: Fn(&str) -> Option<String>>(lookup: &F) -> Result<u64, String> {
    parse_positive_u64_env(
        lookup,
        ENV_S3_OPERATION_TIMEOUT_MS,
        DEFAULT_BACKUP_S3_OPERATION_TIMEOUT_MS,
        MIN_BACKUP_S3_OPERATION_TIMEOUT_MS,
        u64::MAX,
    )
}

fn parse_transfer_limits<F: Fn(&str) -> Option<String>>(
    lookup: &F,
) -> Result<(u64, usize), String> {
    let max_dump_bytes = parse_positive_u64_env(
        lookup,
        ENV_BACKUP_MAX_DUMP_BYTES,
        super::s3_sync::DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        1,
        u64::MAX,
    )?;
    let max_object_u64 = parse_positive_u64_env(
        lookup,
        ENV_BACKUP_MAX_OBJECT_BYTES,
        super::s3_sync::DEFAULT_TRANSFER_MAX_OBJECT_BYTES as u64,
        1,
        usize::MAX as u64,
    )?;
    Ok((max_dump_bytes, max_object_u64 as usize))
}

fn parse_s3_config<F: Fn(&str) -> Option<String>>(
    lookup: &F,
    keys: &S3EnvKeys<'_>,
) -> Result<S3Config, String> {
    let bucket = require_non_empty(lookup, keys.bucket)?;
    let access_key = require_non_empty(lookup, keys.access_key)?;
    let secret_key = require_non_empty(lookup, keys.secret_key)?;
    let endpoint = optional_non_empty(lookup, keys.endpoint);
    let region =
        optional_non_empty(lookup, keys.region).unwrap_or_else(|| DEFAULT_S3_REGION.to_string());
    let key_prefix = normalize_s3_prefix(optional_non_empty(lookup, keys.prefix).as_deref())?;
    let force_path_style = parse_bool_env(lookup, keys.force_path_style, endpoint.is_some())?;
    let ensure_bucket = parse_bool_env(lookup, keys.ensure_bucket, false)?;
    let session_token = optional_non_empty(lookup, keys.session_token);
    let operation_timeout_ms = parse_operation_timeout_ms(lookup)?;

    let mut cfg = S3Config::new(bucket, region, access_key, secret_key);
    cfg.endpoint = endpoint;
    cfg.key_prefix = key_prefix;
    cfg.force_path_style = force_path_style;
    cfg.ensure_bucket = ensure_bucket;
    cfg.session_token = session_token;
    cfg.operation_timeout_ms = operation_timeout_ms;
    cfg.validate()
        .map_err(|err| format!("invalid S3 configuration ({}): {err}", keys.bucket))?;
    Ok(cfg)
}

/// Environment configuration consumed by `agistack-operator backup-exec`.
#[derive(Clone)]
pub struct BackupExecEnv {
    pub backup_id: String,
    pub cluster_name: String,
    pub cluster_namespace: String,
    pub cluster_image: String,
    pub include_s3_artifacts: bool,
    pub database_url: String,
    pub vault_master_key: Option<String>,
    pub source_s3: Option<S3Config>,
    pub backup_s3: S3Config,
    pub scratch_dir: PathBuf,
    pub termination_log_path: PathBuf,
    pub max_dump_bytes: u64,
    pub max_object_bytes: usize,
}

impl fmt::Debug for BackupExecEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackupExecEnv")
            .field("backup_id", &self.backup_id)
            .field("cluster_name", &self.cluster_name)
            .field("cluster_namespace", &self.cluster_namespace)
            .field("cluster_image", &self.cluster_image)
            .field("include_s3_artifacts", &self.include_s3_artifacts)
            .field("database_url", &"[REDACTED]")
            .field(
                "vault_master_key",
                &self.vault_master_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("source_s3", &self.source_s3)
            .field("backup_s3", &self.backup_s3)
            .field("scratch_dir", &self.scratch_dir)
            .field("termination_log_path", &self.termination_log_path)
            .finish()
    }
}

impl BackupExecEnv {
    /// Parse configuration from the current process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Parse configuration using an injected lookup closure (used by unit tests).
    pub fn from_lookup<F>(lookup: F) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let backup_id = require_non_empty(&lookup, ENV_BACKUP_ID)?;
        let cluster_name = require_non_empty(&lookup, ENV_CLUSTER_NAME)?;
        let cluster_namespace = require_non_empty(&lookup, ENV_CLUSTER_NAMESPACE)?;
        let cluster_image = require_non_empty(&lookup, ENV_CLUSTER_IMAGE)?;
        let include_s3_artifacts = parse_bool_env(&lookup, ENV_BACKUP_INCLUDE_S3, true)?;
        let database_url = require_non_empty(&lookup, ENV_DATABASE_URL)?;
        let vault_master_key = optional_non_empty(&lookup, ENV_VAULT_MASTER_KEY);
        let backup_s3 = parse_s3_config(&lookup, &BACKUP_S3_ENV_KEYS)?;
        let source_s3 = if include_s3_artifacts
            || optional_non_empty(&lookup, ENV_SOURCE_S3_BUCKET).is_some()
        {
            Some(parse_s3_config(&lookup, &SOURCE_S3_ENV_KEYS)?)
        } else {
            None
        };
        let scratch_dir = PathBuf::from(
            optional_non_empty(&lookup, ENV_SCRATCH_DIR)
                .unwrap_or_else(|| SCRATCH_TMP_PATH.to_string()),
        );
        let termination_log_path = PathBuf::from(
            optional_non_empty(&lookup, ENV_TERMINATION_LOG_PATH)
                .unwrap_or_else(|| TERMINATION_LOG_PATH.to_string()),
        );
        let (max_dump_bytes, max_object_bytes) = parse_transfer_limits(&lookup)?;

        let env = Self {
            backup_id,
            cluster_name,
            cluster_namespace,
            cluster_image,
            include_s3_artifacts,
            database_url,
            vault_master_key,
            source_s3,
            backup_s3,
            scratch_dir,
            termination_log_path,
            max_dump_bytes,
            max_object_bytes,
        };
        env.validate()?;
        Ok(env)
    }

    pub fn transfer_limits(&self) -> super::s3_sync::TransferLimits {
        super::s3_sync::TransferLimits {
            max_object_bytes: self.max_object_bytes,
            max_dump_bytes: self.max_dump_bytes,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.max_dump_bytes == 0 {
            return Err(format!("{ENV_BACKUP_MAX_DUMP_BYTES} must be >= 1 byte"));
        }
        if self.max_object_bytes == 0 {
            return Err(format!("{ENV_BACKUP_MAX_OBJECT_BYTES} must be >= 1 byte"));
        }
        let _ = backup_root_prefix(self.backup_s3.key_prefix.as_deref(), &self.backup_id)?;
        let _ = PgConnectionConfig::parse_database_url(&self.database_url)?;
        if let Some(ref key) = self.vault_master_key {
            let _ = compute_vault_key_fingerprint(key)?;
        }
        if self.include_s3_artifacts {
            let src = self.source_s3.as_ref().ok_or_else(|| {
                "source S3 configuration is required when includeS3Artifacts is true".to_string()
            })?;
            validate_backup_s3_prefixes(
                &src.bucket,
                src.key_prefix.as_deref(),
                &self.backup_s3.bucket,
                self.backup_s3.key_prefix.as_deref(),
                true,
            )?;
        }
        Ok(())
    }

    pub(crate) fn secret_values(&self) -> Vec<String> {
        collect_secret_values(
            &self.database_url,
            self.vault_master_key.as_deref(),
            self.source_s3.as_ref(),
            &self.backup_s3,
        )
    }
}

fn collect_secret_values(
    database_url: &str,
    vault_master_key: Option<&str>,
    source_s3: Option<&S3Config>,
    backup_s3: &S3Config,
) -> Vec<String> {
    let mut secrets = vec![
        database_url.to_string(),
        backup_s3.access_key.clone(),
        backup_s3.secret_key.clone(),
    ];
    if let Ok(conn) = PgConnectionConfig::parse_database_url(database_url) {
        if let Some(ref pw) = conn.password {
            secrets.push(pw.clone());
        }
    }
    if let Some(ref tok) = backup_s3.session_token {
        secrets.push(tok.clone());
    }
    if let Some(key) = vault_master_key {
        secrets.push(key.to_string());
    }
    if let Some(src) = source_s3 {
        secrets.push(src.access_key.clone());
        secrets.push(src.secret_key.clone());
        if let Some(ref tok) = src.session_token {
            secrets.push(tok.clone());
        }
    }
    secrets
}

/// Environment configuration consumed by `agistack-operator restore-exec [--validate-only]`.
#[derive(Clone)]
pub struct RestoreExecEnv {
    pub restore_name: String,
    pub cluster_name: String,
    pub cluster_namespace: String,
    pub manifest_key: String,
    pub restore_s3_artifacts: bool,
    pub purge_s3_prefix_before_restore: bool,
    pub ignore_vault_key_mismatch: bool,
    pub validate_only: bool,
    pub database_url: String,
    pub vault_master_key: Option<String>,
    pub source_s3: Option<S3Config>,
    pub backup_s3: S3Config,
    pub scratch_dir: PathBuf,
    pub termination_log_path: PathBuf,
    pub max_dump_bytes: u64,
    pub max_object_bytes: usize,
}

impl fmt::Debug for RestoreExecEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestoreExecEnv")
            .field("restore_name", &self.restore_name)
            .field("cluster_name", &self.cluster_name)
            .field("cluster_namespace", &self.cluster_namespace)
            .field("manifest_key", &self.manifest_key)
            .field("restore_s3_artifacts", &self.restore_s3_artifacts)
            .field(
                "purge_s3_prefix_before_restore",
                &self.purge_s3_prefix_before_restore,
            )
            .field("ignore_vault_key_mismatch", &self.ignore_vault_key_mismatch)
            .field("validate_only", &self.validate_only)
            .field("database_url", &"[REDACTED]")
            .field(
                "vault_master_key",
                &self.vault_master_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("source_s3", &self.source_s3)
            .field("backup_s3", &self.backup_s3)
            .field("scratch_dir", &self.scratch_dir)
            .field("termination_log_path", &self.termination_log_path)
            .field("max_dump_bytes", &self.max_dump_bytes)
            .field("max_object_bytes", &self.max_object_bytes)
            .finish()
    }
}

impl RestoreExecEnv {
    /// Parse configuration from the current process environment.
    pub fn from_env(cli_validate_only: bool) -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok(), cli_validate_only)
    }

    /// Parse configuration using an injected lookup closure (used by unit tests).
    pub fn from_lookup<F>(lookup: F, cli_validate_only: bool) -> Result<Self, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let restore_name = require_non_empty(&lookup, ENV_RESTORE_NAME)?;
        let cluster_name = require_non_empty(&lookup, ENV_CLUSTER_NAME)?;
        let cluster_namespace = require_non_empty(&lookup, ENV_CLUSTER_NAMESPACE)?;
        let manifest_key = require_non_empty(&lookup, ENV_RESTORE_MANIFEST_KEY)?;
        let restore_s3_artifacts = parse_bool_env(&lookup, ENV_RESTORE_S3_ARTIFACTS, true)?;
        let purge_s3_prefix_before_restore =
            parse_bool_env(&lookup, ENV_RESTORE_PURGE_S3_PREFIX, false)?;
        let ignore_vault_key_mismatch =
            parse_bool_env(&lookup, ENV_RESTORE_IGNORE_VAULT_KEY_MISMATCH, false)?;
        let env_validate_only = parse_bool_env(&lookup, ENV_RESTORE_VALIDATE_ONLY, false)?;
        let validate_only = cli_validate_only || env_validate_only;
        let database_url = require_non_empty(&lookup, ENV_DATABASE_URL)?;
        let vault_master_key = optional_non_empty(&lookup, ENV_VAULT_MASTER_KEY);
        let backup_s3 = parse_s3_config(&lookup, &BACKUP_S3_ENV_KEYS)?;
        let source_s3 = if restore_s3_artifacts
            || optional_non_empty(&lookup, ENV_SOURCE_S3_BUCKET).is_some()
        {
            Some(parse_s3_config(&lookup, &SOURCE_S3_ENV_KEYS)?)
        } else {
            None
        };
        let scratch_dir = PathBuf::from(
            optional_non_empty(&lookup, ENV_SCRATCH_DIR)
                .unwrap_or_else(|| SCRATCH_TMP_PATH.to_string()),
        );
        let termination_log_path = PathBuf::from(
            optional_non_empty(&lookup, ENV_TERMINATION_LOG_PATH)
                .unwrap_or_else(|| TERMINATION_LOG_PATH.to_string()),
        );
        let (max_dump_bytes, max_object_bytes) = parse_transfer_limits(&lookup)?;

        let env = Self {
            restore_name,
            cluster_name,
            cluster_namespace,
            manifest_key,
            restore_s3_artifacts,
            purge_s3_prefix_before_restore,
            ignore_vault_key_mismatch,
            validate_only,
            database_url,
            vault_master_key,
            source_s3,
            backup_s3,
            scratch_dir,
            termination_log_path,
            max_dump_bytes,
            max_object_bytes,
        };
        env.validate()?;
        Ok(env)
    }

    pub fn transfer_limits(&self) -> super::s3_sync::TransferLimits {
        super::s3_sync::TransferLimits {
            max_object_bytes: self.max_object_bytes,
            max_dump_bytes: self.max_dump_bytes,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.max_dump_bytes == 0 {
            return Err(format!("{ENV_BACKUP_MAX_DUMP_BYTES} must be >= 1 byte"));
        }
        if self.max_object_bytes == 0 {
            return Err(format!("{ENV_BACKUP_MAX_OBJECT_BYTES} must be >= 1 byte"));
        }
        validate_relative_object_key(&self.manifest_key, ENV_RESTORE_MANIFEST_KEY)?;
        ensure_key_under_prefix(
            &self.manifest_key,
            self.backup_s3.key_prefix.as_deref(),
            ENV_RESTORE_MANIFEST_KEY,
        )?;
        if self.purge_s3_prefix_before_restore && !self.restore_s3_artifacts {
            return Err(
                "purgeS3PrefixBeforeRestore cannot be enabled when restoreS3Artifacts is false"
                    .into(),
            );
        }
        let _ = PgConnectionConfig::parse_database_url(&self.database_url)?;
        if let Some(ref key) = self.vault_master_key {
            let _ = compute_vault_key_fingerprint(key)?;
        }
        if self.restore_s3_artifacts && self.source_s3.is_none() {
            return Err(
                "source S3 configuration is required when restoreS3Artifacts is true".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn secret_values(&self) -> Vec<String> {
        collect_secret_values(
            &self.database_url,
            self.vault_master_key.as_deref(),
            self.source_s3.as_ref(),
            &self.backup_s3,
        )
    }
}
