//! Immutable content-addressed S3/MinIO object store for signed `.agipkg` plugin archives.
//!
//! Layout under the cluster S3 key prefix (RFC 0001 v1.1 Section 5.2 & 5.4):
//! `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts/<archive_sha256>.g<storage_generation>.agipkg`
//!
//! Security & durability invariants:
//! - Every store instance is bound to a single validated `project_id`, aligning S3 object-key
//!   ownership 1:1 with PostgreSQL `plugin_artifacts(project_id, archive_sha256)` reference
//!   accounting so GC in project A can never delete an object referenced by project B.
//! - Every key includes a monotonic `storage_generation >= 1` allocated by PostgreSQL so GC
//!   tombstones and delayed `DeleteObject` calls for `.g<old_gen>` can never delete a freshly
//!   re-uploaded `.g<old_gen+1>` object.
//! - Objects are written once with conditional `If-None-Match: "*"`; HTTP `412` succeeds
//!   only after read-back confirms byte-for-byte and SHA-256 identity.
//! - HTTP `409` or transient errors never fall back to unconditional overwrite.
//! - Every read enforces the `64 MiB` `.agipkg` ceiling and re-verifies SHA-256 before
//!   returning bytes to callers (which still perform full `.agipkg` canonical decode and
//!   Ed25519 signature verification locally).

use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_types::retry::RetryConfig;
use sha2::{Digest, Sha256};

use crate::config::{
    validate_id, validate_key_prefix, S3Config, DEFAULT_OPERATION_TIMEOUT_MS,
    DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS, DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
};
use crate::S3ObjectStore;

/// Top-level S3 sub-namespace reserved for immutable signed `.agipkg` plugin archives.
pub const PLUGIN_ARTIFACT_NAMESPACE: &str = "plugins/v1";

/// Maximum signed `.agipkg` archive size (`64 MiB`, matching `agipkg::codec` ceiling and
/// staying strictly below `AgiStackBackup`'s `512 MiB` per-object transfer limit).
pub const MAX_PLUGIN_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

const PLUGIN_ARTIFACT_SUFFIX: &str = ".agipkg";
const PLUGIN_ARTIFACT_CONTENT_TYPE: &str = "application/octet-stream";
const BODY_RETRY_BASE_BACKOFF_MS: u64 = 50;

/// Outcome of an immutable conditional plugin artifact upload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PutPluginArtifact {
    /// Object did not exist and was created atomically with `If-None-Match: *`.
    Created,
    /// Object already existed (`412 Precondition Failed`) and read-back verified
    /// exact byte-for-byte and SHA-256 identity.
    Identical,
}

/// Canonical `(archive_sha256, storage_generation)` identity within a project prefix.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct PluginArtifactKey {
    pub archive_sha256: String,
    pub storage_generation: u64,
}

/// Verified metadata returned after storing an immutable `.agipkg` archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredPluginArtifact {
    pub object_key: String,
    pub project_id: String,
    pub archive_sha256: String,
    pub storage_generation: u64,
    pub byte_len: u64,
    pub outcome: PutPluginArtifact,
}

/// Immutable S3/MinIO blob adapter scoped to a single validated `project_id`.
#[derive(Clone)]
pub struct S3PluginArtifactStore {
    backend: S3ObjectStore,
    project_id: String,
    prefix: String,
    max_bytes: usize,
    operation_timeout: Duration,
    attempt_timeout: Option<Duration>,
    max_attempts: u32,
}

enum BodyReadError {
    Oversized(CoreError),
    StreamIo,
}

async fn read_body_bounded(
    mut body: ByteStream,
    key: &str,
    max_bytes: usize,
    expected_len: Option<u64>,
) -> Result<Vec<u8>, BodyReadError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = body.try_next().await.map_err(|_| BodyReadError::StreamIo)? {
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(BodyReadError::Oversized(failure(format!(
                "stored plugin artifact '{key}' exceeds byte limit ({max_bytes})"
            ))));
        }
        bytes.extend_from_slice(&chunk);
    }
    if let Some(expected) = expected_len {
        if bytes.len() as u64 != expected {
            return Err(BodyReadError::StreamIo);
        }
    }
    Ok(bytes)
}

fn failure(reason: impl Into<String>) -> CoreError {
    CoreError::Storage(reason.into())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Validate a canonical 64-character lowercase hexadecimal SHA-256 digest.
pub fn validate_archive_sha256(digest: &str) -> CoreResult<()> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CoreError::Plan(
            "invalid plugin archive sha256: expected 64 lowercase hex characters".into(),
        ));
    }
    Ok(())
}

/// Validate a positive monotonic storage generation (`>= 1`).
pub fn validate_storage_generation(storage_generation: u64) -> CoreResult<()> {
    if storage_generation == 0 {
        return Err(CoreError::Plan(
            "invalid plugin artifact storage_generation: must be >= 1".into(),
        ));
    }
    Ok(())
}

fn parse_canonical_artifact_filename(filename: &str) -> Option<PluginArtifactKey> {
    if filename.contains('/') {
        return None;
    }
    let stem = filename.strip_suffix(PLUGIN_ARTIFACT_SUFFIX)?;
    let (digest, gen_str) = stem.split_once(".g")?;
    validate_archive_sha256(digest).ok()?;
    if gen_str.is_empty()
        || gen_str.starts_with('0')
        || !gen_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let storage_generation = gen_str.parse::<u64>().ok()?;
    validate_storage_generation(storage_generation).ok()?;
    Some(PluginArtifactKey {
        archive_sha256: digest.to_string(),
        storage_generation,
    })
}

fn map_service_error_status(status: u16, dbg: &str, fallback: &str) -> CoreError {
    if status == 403 || dbg.contains("AccessDenied") {
        failure("S3 plugin artifact access denied (403)")
    } else if status == 404 && dbg.contains("NoSuchBucket") {
        failure("S3 plugin artifact bucket not found (NoSuchBucket)")
    } else if status >= 500 {
        failure(format!("{fallback} (HTTP {status})"))
    } else {
        failure(fallback)
    }
}

impl S3PluginArtifactStore {
    /// Create a plugin artifact store bound strictly to
    /// `[<key_prefix>/]plugins/v1/projects/<project_id>/artifacts`.
    pub fn new(
        backend: S3ObjectStore,
        key_prefix: Option<&str>,
        project_id: &str,
    ) -> CoreResult<Self> {
        validate_id(project_id).map_err(|_| {
            CoreError::Plan(format!("invalid plugin artifact project_id '{project_id}'"))
        })?;
        let prefix = match key_prefix {
            Some(raw) => {
                let clean = validate_key_prefix(raw)?;
                format!("{clean}/{PLUGIN_ARTIFACT_NAMESPACE}/projects/{project_id}/artifacts")
            }
            None => format!("{PLUGIN_ARTIFACT_NAMESPACE}/projects/{project_id}/artifacts"),
        };
        Ok(Self {
            backend,
            project_id: project_id.to_string(),
            prefix,
            max_bytes: MAX_PLUGIN_ARTIFACT_BYTES,
            operation_timeout: Duration::from_millis(DEFAULT_OPERATION_TIMEOUT_MS),
            attempt_timeout: Some(Duration::from_millis(
                DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS,
            )),
            max_attempts: DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS,
        })
    }

    /// Connect a dedicated [`S3PluginArtifactStore`] client with opt-in plugin-artifact
    /// bounded retries (`3`) and per-attempt timeout (`min(15_000ms, operation_timeout_ms)`)
    /// applied whenever `cfg` leaves those fields unset, without modifying shared/backup clients.
    pub async fn connect_with_config(cfg: &S3Config, project_id: &str) -> CoreResult<Self> {
        validate_id(project_id).map_err(|_| {
            CoreError::Plan(format!("invalid plugin artifact project_id '{project_id}'"))
        })?;
        let mut effective = cfg.clone();
        if effective.max_retry_attempts.is_none() {
            effective.max_retry_attempts = Some(DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS);
        }
        if effective.operation_attempt_timeout_ms.is_none() {
            effective.operation_attempt_timeout_ms = Some(
                DEFAULT_PLUGIN_ARTIFACT_ATTEMPT_TIMEOUT_MS.min(effective.operation_timeout_ms),
            );
        }
        let store = crate::connect_with_config(&effective).await?;
        Self::new(store, effective.key_prefix.as_deref(), project_id)?.with_s3_config(&effective)
    }

    /// Synchronize streaming `GetObject` body-consumption timeouts and body-retry limits
    /// with a validated [`S3Config`].
    ///
    /// [`S3PluginArtifactStore::connect_with_config`] applies this automatically; callers
    /// wrapping a pre-built [`S3ObjectStore`] via [`S3PluginArtifactStore::new`] can chain
    /// this method so body streaming honors the same transfer deadlines and retry ceiling.
    pub fn with_s3_config(mut self, cfg: &S3Config) -> CoreResult<Self> {
        cfg.validate()?;
        self.operation_timeout = Duration::from_millis(cfg.operation_timeout_ms);
        self.attempt_timeout = cfg.operation_attempt_timeout_ms.map(Duration::from_millis);
        self.max_attempts = cfg
            .max_retry_attempts
            .unwrap_or(DEFAULT_PLUGIN_ARTIFACT_MAX_RETRY_ATTEMPTS);
        Ok(self)
    }

    /// Override maximum allowed archive size (strictly clamped to `1..=MAX_PLUGIN_ARTIFACT_BYTES`).
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.clamp(1, MAX_PLUGIN_ARTIFACT_BYTES);
        self
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn scope_prefix(&self) -> &str {
        &self.prefix
    }

    /// Resolve the canonical S3 object key for a validated lowercase SHA-256 digest and
    /// monotonic `storage_generation >= 1`.
    pub fn object_key(&self, archive_sha256: &str, storage_generation: u64) -> CoreResult<String> {
        validate_archive_sha256(archive_sha256)?;
        validate_storage_generation(storage_generation)?;
        Ok(format!(
            "{}/{archive_sha256}.g{storage_generation}{PLUGIN_ARTIFACT_SUFFIX}",
            self.prefix
        ))
    }

    /// Upload a signed `.agipkg` archive immutably at `storage_generation` using `If-None-Match: *`.
    ///
    /// Computes `archive_sha256` from `bytes` and rejects empty, zero-generation, or oversized
    /// payloads before performing any network I/O.
    pub async fn put_once(
        &self,
        storage_generation: u64,
        bytes: &[u8],
    ) -> CoreResult<StoredPluginArtifact> {
        validate_storage_generation(storage_generation)?;
        self.validate_payload_bounds(bytes)?;
        let digest = sha256_hex(bytes);
        self.put_once_inner(&digest, storage_generation, bytes)
            .await
    }

    /// Upload a signed `.agipkg` archive immutably at `storage_generation` after verifying
    /// `sha256(bytes) == expected_sha256`.
    pub async fn put_once_expected(
        &self,
        expected_sha256: &str,
        storage_generation: u64,
        bytes: &[u8],
    ) -> CoreResult<StoredPluginArtifact> {
        validate_archive_sha256(expected_sha256)?;
        validate_storage_generation(storage_generation)?;
        self.validate_payload_bounds(bytes)?;
        let actual = sha256_hex(bytes);
        if actual != expected_sha256 {
            return Err(CoreError::Plan(format!(
                "plugin artifact digest mismatch before upload: expected {expected_sha256}, computed {actual}"
            )));
        }
        self.put_once_inner(expected_sha256, storage_generation, bytes)
            .await
    }

    fn validate_payload_bounds(&self, bytes: &[u8]) -> CoreResult<()> {
        if bytes.is_empty() {
            return Err(CoreError::Plan(
                "plugin artifact archive must not be empty".into(),
            ));
        }
        if bytes.len() > self.max_bytes {
            return Err(CoreError::Plan(format!(
                "plugin artifact archive ({} bytes) exceeds limit ({} bytes)",
                bytes.len(),
                self.max_bytes
            )));
        }
        Ok(())
    }

    async fn put_once_inner(
        &self,
        archive_sha256: &str,
        storage_generation: u64,
        bytes: &[u8],
    ) -> CoreResult<StoredPluginArtifact> {
        let key = self.object_key(archive_sha256, storage_generation)?;
        match self
            .backend
            .client
            .put_object()
            .bucket(&self.backend.bucket)
            .key(&key)
            .if_none_match("*")
            .content_type(PLUGIN_ARTIFACT_CONTENT_TYPE)
            .body(ByteStream::from(bytes.to_vec()))
            .send()
            .await
        {
            Ok(_) => Ok(StoredPluginArtifact {
                object_key: key,
                project_id: self.project_id.clone(),
                archive_sha256: archive_sha256.to_string(),
                storage_generation,
                byte_len: bytes.len() as u64,
                outcome: PutPluginArtifact::Created,
            }),
            Err(SdkError::ServiceError(context)) if context.raw().status().as_u16() == 412 => {
                match self.read_key_bounded(&key).await? {
                    Some(existing)
                        if existing.len() == bytes.len()
                            && existing.as_slice() == bytes
                            && sha256_hex(&existing) == archive_sha256 =>
                    {
                        Ok(StoredPluginArtifact {
                            object_key: key,
                            project_id: self.project_id.clone(),
                            archive_sha256: archive_sha256.to_string(),
                            storage_generation,
                            byte_len: bytes.len() as u64,
                            outcome: PutPluginArtifact::Identical,
                        })
                    }
                    _ => Err(failure("immutable plugin artifact conflict")),
                }
            }
            Err(SdkError::ServiceError(context)) => {
                let status = context.raw().status().as_u16();
                let dbg = format!("{:?}", context.err());
                Err(map_service_error_status(
                    status,
                    &dbg,
                    "conditional plugin artifact write unavailable",
                ))
            }
            Err(_) => Err(failure("conditional plugin artifact write unavailable")),
        }
    }

    /// Download a stored `.agipkg` archive at `storage_generation` with strict size ceiling
    /// and SHA-256 verification.
    ///
    /// Returns `Ok(None)` only on `404 NoSuchKey`; `NoSuchBucket`, oversized streams, and
    /// digest mismatches fail closed with `Err`.
    pub async fn get_verified(
        &self,
        archive_sha256: &str,
        storage_generation: u64,
    ) -> CoreResult<Option<Vec<u8>>> {
        let key = self.object_key(archive_sha256, storage_generation)?;
        let Some(bytes) = self.read_key_bounded(&key).await? else {
            return Ok(None);
        };
        let actual = sha256_hex(&bytes);
        if actual != archive_sha256 {
            return Err(failure(format!(
                "plugin artifact digest mismatch for '{key}': expected {archive_sha256}, got {actual}"
            )));
        }
        Ok(Some(bytes))
    }

    /// Check whether a validated `(archive_sha256, storage_generation)` object exists via `HeadObject`.
    pub async fn exists(&self, archive_sha256: &str, storage_generation: u64) -> CoreResult<bool> {
        let key = self.object_key(archive_sha256, storage_generation)?;
        match self
            .backend
            .client
            .head_object()
            .bucket(&self.backend.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(_) => Ok(true),
            Err(SdkError::ServiceError(context)) if context.raw().status().as_u16() == 404 => {
                let dbg = format!("{:?}", context.err());
                if dbg.contains("NoSuchBucket") {
                    return Err(map_service_error_status(
                        404,
                        &dbg,
                        "plugin artifact stat unavailable",
                    ));
                }
                Ok(false)
            }
            Err(SdkError::ServiceError(context)) => {
                let status = context.raw().status().as_u16();
                let dbg = format!("{:?}", context.err());
                Err(map_service_error_status(
                    status,
                    &dbg,
                    "plugin artifact stat unavailable",
                ))
            }
            Err(_) => Err(failure("plugin artifact stat unavailable")),
        }
    }

    /// Delete an unreferenced retired generation `.agipkg` object strictly inside `{self.prefix}/`.
    ///
    /// Callers MUST first commit the `'deleting'` tombstone and `plugin_s3_gc_queue` entry in
    /// PostgreSQL (and verify absence of active `backup_snapshot` pins) before invoking this method.
    pub async fn delete_unreferenced(
        &self,
        archive_sha256: &str,
        storage_generation: u64,
    ) -> CoreResult<()> {
        let key = self.object_key(archive_sha256, storage_generation)?;
        let required_prefix = format!("{}/", self.prefix);
        if !key.starts_with(&required_prefix) {
            return Err(failure(
                "refused to delete S3 plugin artifact outside project namespace prefix",
            ));
        }
        match self
            .backend
            .client
            .delete_object()
            .bucket(&self.backend.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(SdkError::ServiceError(context)) => {
                let status = context.raw().status().as_u16();
                let dbg = format!("{:?}", context.err());
                Err(map_service_error_status(
                    status,
                    &dbg,
                    "plugin artifact delete unavailable",
                ))
            }
            Err(_) => Err(failure("plugin artifact delete unavailable")),
        }
    }

    /// List all canonical `<archive_sha256>.g<storage_generation>.agipkg` entries stored strictly
    /// directly under `{self.prefix}/`, sorted deterministically by `(archive_sha256, storage_generation)`.
    pub async fn list_artifacts(&self) -> CoreResult<Vec<PluginArtifactKey>> {
        let required_prefix = format!("{}/", self.prefix);
        let mut keys = Vec::new();
        let mut continuation: Option<String> = None;
        loop {
            let mut req = self
                .backend
                .client
                .list_objects_v2()
                .bucket(&self.backend.bucket)
                .prefix(&required_prefix);
            if let Some(token) = &continuation {
                req = req.continuation_token(token);
            }
            let out = match req.send().await {
                Ok(out) => out,
                Err(SdkError::ServiceError(context)) => {
                    let status = context.raw().status().as_u16();
                    let dbg = format!("{:?}", context.err());
                    return Err(map_service_error_status(
                        status,
                        &dbg,
                        "plugin artifact list unavailable",
                    ));
                }
                Err(_) => return Err(failure("plugin artifact list unavailable")),
            };
            for obj in out.contents() {
                if let Some(key) = obj.key() {
                    if let Some(rest) = key.strip_prefix(&required_prefix) {
                        if let Some(parsed) = parse_canonical_artifact_filename(rest) {
                            keys.push(parsed);
                        }
                    }
                }
            }
            if out.is_truncated().unwrap_or(false) {
                continuation = out.next_continuation_token().map(str::to_string);
                if continuation.is_none() {
                    break;
                }
            } else {
                break;
            }
        }
        keys.sort();
        keys.dedup();
        Ok(keys)
    }

    async fn read_key_bounded(&self, key: &str) -> CoreResult<Option<Vec<u8>>> {
        let op_deadline = tokio::time::Instant::now() + self.operation_timeout;
        let max_attempts = self.max_attempts.max(1);

        for attempt in 1..=max_attempts {
            let attempt_start = tokio::time::Instant::now();
            let remaining_op = op_deadline.saturating_duration_since(attempt_start);
            if remaining_op.is_zero() {
                return Err(failure("plugin artifact read timed out"));
            }
            let attempt_budget = self
                .attempt_timeout
                .map_or(remaining_op, |t| t.min(remaining_op));
            let attempt_deadline = attempt_start + attempt_budget;

            // Disable SDK-internal retries for GetObject so HTTP failures, header timeouts,
            // body timeouts, and mid-stream truncations share one bounded `1..=max_attempts`
            // ceiling and one per-attempt deadline across headers + body.
            let send_res = tokio::time::timeout_at(
                attempt_deadline,
                self.backend
                    .client
                    .get_object()
                    .bucket(&self.backend.bucket)
                    .key(key)
                    .customize()
                    .config_override(
                        aws_sdk_s3::config::Builder::new().retry_config(RetryConfig::disabled()),
                    )
                    .send(),
            )
            .await;

            let retry_err = match send_res {
                Ok(Ok(out)) => {
                    if out
                        .content_length()
                        .is_some_and(|n| n < 0 || n as u64 > self.max_bytes as u64)
                    {
                        return Err(failure(format!(
                            "stored plugin artifact '{key}' exceeds byte limit ({})",
                            self.max_bytes
                        )));
                    }
                    let expected_len = out.content_length().map(|n| n as u64);

                    match tokio::time::timeout_at(
                        attempt_deadline,
                        read_body_bounded(out.body, key, self.max_bytes, expected_len),
                    )
                    .await
                    {
                        Ok(Ok(bytes)) => return Ok(Some(bytes)),
                        Ok(Err(BodyReadError::Oversized(err))) => return Err(err),
                        Ok(Err(BodyReadError::StreamIo)) => {
                            failure("plugin artifact read unavailable")
                        }
                        Err(_) => failure("plugin artifact read timed out"),
                    }
                }
                Err(_) | Ok(Err(SdkError::TimeoutError(_))) => {
                    failure("plugin artifact read timed out")
                }
                Ok(Err(SdkError::ServiceError(context)))
                    if context.raw().status().as_u16() == 404 =>
                {
                    if context.err().is_no_such_key() {
                        return Ok(None);
                    }
                    let dbg = format!("{:?}", context.err());
                    return Err(map_service_error_status(
                        404,
                        &dbg,
                        "plugin artifact read unavailable",
                    ));
                }
                Ok(Err(SdkError::ServiceError(context))) => {
                    let status = context.raw().status().as_u16();
                    let dbg = format!("{:?}", context.err());
                    let err =
                        map_service_error_status(status, &dbg, "plugin artifact read unavailable");
                    if status == 408
                        || status == 429
                        || status >= 500
                        || dbg.contains("RequestTimeout")
                    {
                        err
                    } else {
                        return Err(err);
                    }
                }
                Ok(Err(SdkError::DispatchFailure(_) | SdkError::ResponseError(_))) => {
                    failure("plugin artifact read unavailable")
                }
                Ok(Err(_)) => return Err(failure("plugin artifact read unavailable")),
            };

            if attempt >= max_attempts {
                return Err(retry_err);
            }
            let shift = 1u64
                .checked_shl(attempt.saturating_sub(1))
                .unwrap_or(u64::MAX);
            let backoff = Duration::from_millis(BODY_RETRY_BASE_BACKOFF_MS.saturating_mul(shift));
            let remaining_after_fail =
                op_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining_after_fail <= backoff {
                return Err(retry_err);
            }
            tokio::time::sleep(backoff).await;
        }

        Err(failure("plugin artifact read unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_sha256_and_generation_validators_enforce_canonical_format() {
        let valid = "0123456789abcdef".repeat(4);
        assert!(validate_archive_sha256(&valid).is_ok());
        assert!(validate_storage_generation(1).is_ok());
        assert!(validate_storage_generation(0).is_err());

        for bad in [
            "",
            "0123456789abcdef",
            &"0123456789ABCDEF".repeat(4),
            &"z".repeat(64),
            &"a".repeat(63),
            &"a".repeat(65),
        ] {
            assert!(validate_archive_sha256(bad).is_err());
        }

        assert_eq!(
            parse_canonical_artifact_filename(&format!("{valid}.g1.agipkg")),
            Some(PluginArtifactKey {
                archive_sha256: valid.clone(),
                storage_generation: 1,
            })
        );
        for bad_name in [
            format!("{valid}.agipkg"),
            format!("{valid}.g0.agipkg"),
            format!("{valid}.g01.agipkg"),
            format!("{valid}.gabc.agipkg"),
            format!("nested/{valid}.g1.agipkg"),
        ] {
            assert_eq!(parse_canonical_artifact_filename(&bad_name), None);
        }
    }
}
