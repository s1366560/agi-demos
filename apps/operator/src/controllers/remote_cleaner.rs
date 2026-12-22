//! Remote S3 backup prefix cleanup port (`RemoteBackupCleaner`) and production
//! `S3RemoteBackupCleaner` backed by Kubernetes Secrets + `agistack-storage-s3`.

use agistack_core::ports::ObjectStore;
use agistack_storage_s3::{connect_with_config, S3Config};
use async_trait::async_trait;
use k8s_openapi::api::core::v1::Secret;
use kube::{Api, Client};

use crate::backup_exec::{ensure_key_under_prefix, normalize_s3_prefix, redact_secrets};
use crate::crd::S3BackupDestination;

use super::k8s_port::map_kube_err;
use super::ControllerError;

const DEFAULT_S3_REGION: &str = "us-east-1";

/// Port for deleting remote S3 backup objects during `AgiStackBackup` finalization.
#[async_trait]
pub trait RemoteBackupCleaner: Send + Sync {
    async fn delete_prefix(
        &self,
        ns: &str,
        dest: &S3BackupDestination,
        backup_prefix: &str,
    ) -> Result<u64, ControllerError>;
}

/// Production [`RemoteBackupCleaner`] backed by `kube::Client` Secret reads + `agistack-storage-s3`.
#[derive(Clone)]
pub struct S3RemoteBackupCleaner {
    client: Client,
}

impl S3RemoteBackupCleaner {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

pub(crate) fn secret_utf8_field(
    secret: &Secret,
    key: &str,
    secret_name: &str,
) -> Result<String, String> {
    if let Some(ref data) = secret.data {
        if let Some(raw) = data.get(key) {
            let text = String::from_utf8(raw.0.clone())
                .map_err(|_| format!("Secret '{secret_name}' key '{key}' is not valid UTF-8"))?;
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                return Ok(trimmed);
            }
        }
    }
    if let Some(ref string_data) = secret.string_data {
        if let Some(raw) = string_data.get(key) {
            let trimmed = raw.trim().to_string();
            if !trimmed.is_empty() {
                return Ok(trimmed);
            }
        }
    }
    Err(format!(
        "Secret '{secret_name}' is missing required non-empty key '{key}'"
    ))
}

/// Validate a remote backup prefix is non-empty, normalized, and strictly scoped under `dest.prefix`.
pub(crate) fn validate_remote_cleanup_prefix(
    dest: &S3BackupDestination,
    backup_prefix: &str,
) -> Result<String, ControllerError> {
    let norm = normalize_s3_prefix(Some(backup_prefix))
        .map_err(ControllerError::Validation)?
        .ok_or_else(|| {
            ControllerError::Validation(
                "refusing remote S3 backup cleanup with an empty prefix".into(),
            )
        })?;
    let probe_key = format!("{norm}/manifest.json");
    ensure_key_under_prefix(&probe_key, dest.prefix.as_deref(), "remote backup prefix")
        .map_err(ControllerError::Validation)?;
    Ok(norm)
}

#[async_trait]
impl RemoteBackupCleaner for S3RemoteBackupCleaner {
    async fn delete_prefix(
        &self,
        ns: &str,
        dest: &S3BackupDestination,
        backup_prefix: &str,
    ) -> Result<u64, ControllerError> {
        let norm_prefix = validate_remote_cleanup_prefix(dest, backup_prefix)?;
        let secrets_api: Api<Secret> = Api::namespaced(self.client.clone(), ns);
        let cred_ref = &dest.credentials_secret_ref;
        let secret = secrets_api
            .get_opt(&cred_ref.name)
            .await
            .map_err(map_kube_err)?
            .ok_or_else(|| {
                ControllerError::S3Cleanup(format!(
                    "S3 credentials Secret '{}' not found in namespace '{ns}'",
                    cred_ref.name
                ))
            })?;

        let access_key = secret_utf8_field(&secret, &cred_ref.access_key_id_key, &cred_ref.name)
            .map_err(ControllerError::S3Cleanup)?;
        let secret_key =
            secret_utf8_field(&secret, &cred_ref.secret_access_key_key, &cred_ref.name)
                .map_err(ControllerError::S3Cleanup)?;
        let session_token = match cred_ref.session_token_key.as_deref() {
            Some(key) => Some(
                secret_utf8_field(&secret, key, &cred_ref.name)
                    .map_err(ControllerError::S3Cleanup)?,
            ),
            None => None,
        };

        let mut secret_vals = vec![access_key.as_str(), secret_key.as_str()];
        if let Some(ref tok) = session_token {
            secret_vals.push(tok.as_str());
        }

        let region = dest
            .region
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_S3_REGION);
        let mut cfg = S3Config::new(dest.bucket.trim(), region, &access_key, &secret_key);
        cfg.endpoint = dest.endpoint.clone();
        cfg.force_path_style = dest.force_path_style;
        cfg.ensure_bucket = false;
        cfg.session_token = session_token.clone();

        let store = connect_with_config(&cfg).await.map_err(|err| {
            ControllerError::S3Cleanup(redact_secrets(
                &format!(
                    "failed to connect to backup S3 bucket '{}': {err}",
                    dest.bucket
                ),
                &secret_vals,
            ))
        })?;

        let scope = format!("{norm_prefix}/");
        let keys = store.list(&scope).await.map_err(|err| {
            ControllerError::S3Cleanup(redact_secrets(
                &format!("failed to list remote backup prefix '{scope}': {err}"),
                &secret_vals,
            ))
        })?;

        let mut deleted = 0u64;
        for key in keys {
            if !key.starts_with(&scope) {
                return Err(ControllerError::S3Cleanup(format!(
                    "refusing to delete key '{key}' outside validated prefix '{scope}'"
                )));
            }
            store.delete(&key).await.map_err(|err| {
                ControllerError::S3Cleanup(redact_secrets(
                    &format!("failed to delete remote backup key '{key}': {err}"),
                    &secret_vals,
                ))
            })?;
            deleted += 1;
        }
        Ok(deleted)
    }
}
