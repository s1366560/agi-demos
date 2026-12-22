//! S3 object transfer abstraction, SHA-256 copy/verify, merge vs guarded-purge restore,
//! and disjoint-prefix safety validation.

use std::path::Path;

use agistack_core::ports::ObjectStore;
use agistack_storage_s3::S3ObjectStore;
use async_trait::async_trait;

pub use crate::crd::validate_disjoint_s3_prefixes;

use super::manifest::{
    sha256_bytes_hex, validate_relative_object_key, validate_single_segment, BackupManifest,
    BackupS3Object,
};

/// Default maximum object size (`512 MiB`) permitted when transferring individual S3 artifacts.
pub const DEFAULT_TRANSFER_MAX_OBJECT_BYTES: usize = 512 * 1024 * 1024;
/// Default maximum PostgreSQL dump size (`8 GiB`) streamed to/from disk during backup and restore.
pub const DEFAULT_TRANSFER_MAX_DUMP_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// Symmetric upload and download transfer limits enforced across backup, validate, and restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferLimits {
    pub max_object_bytes: usize,
    pub max_dump_bytes: u64,
}

impl Default for TransferLimits {
    fn default() -> Self {
        Self {
            max_object_bytes: DEFAULT_TRANSFER_MAX_OBJECT_BYTES,
            max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        }
    }
}

/// Abstract S3 key-value and file transfer port for deterministic testing and S3 execution.
#[async_trait]
pub trait ObjectTransferStore: Send + Sync {
    fn max_object_bytes(&self) -> usize {
        DEFAULT_TRANSFER_MAX_OBJECT_BYTES
    }

    fn max_dump_bytes(&self) -> u64 {
        DEFAULT_TRANSFER_MAX_DUMP_BYTES
    }

    async fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String>;
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, String>;
    async fn put_bytes(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<(), String>;
    async fn put_file(
        &self,
        key: &str,
        path: &Path,
        content_type: Option<&str>,
    ) -> Result<u64, String>;
    async fn get_file(&self, key: &str, dest: &Path) -> Result<Option<u64>, String>;
    async fn delete_key(&self, key: &str) -> Result<(), String>;
}

/// Production [`ObjectTransferStore`] backed by [`S3ObjectStore`].
#[derive(Clone)]
pub struct S3TransferAdapter {
    store: S3ObjectStore,
    max_object_bytes: usize,
    max_dump_bytes: u64,
}

impl S3TransferAdapter {
    pub fn new(store: S3ObjectStore) -> Self {
        Self::with_limits(store, TransferLimits::default())
    }

    pub fn with_max_object_bytes(store: S3ObjectStore, max_object_bytes: usize) -> Self {
        Self {
            store,
            max_object_bytes,
            max_dump_bytes: DEFAULT_TRANSFER_MAX_DUMP_BYTES,
        }
    }

    pub fn with_limits(store: S3ObjectStore, limits: TransferLimits) -> Self {
        Self {
            store,
            max_object_bytes: limits.max_object_bytes,
            max_dump_bytes: limits.max_dump_bytes,
        }
    }
}

#[async_trait]
impl ObjectTransferStore for S3TransferAdapter {
    fn max_object_bytes(&self) -> usize {
        self.max_object_bytes
    }

    fn max_dump_bytes(&self) -> u64 {
        self.max_dump_bytes
    }

    async fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String> {
        self.store
            .list(prefix)
            .await
            .map_err(|err| format!("S3 list failed for prefix '{prefix}': {err}"))
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        self.store
            .get_bounded(key, self.max_object_bytes)
            .await
            .map_err(|err| format!("S3 get failed for key '{key}': {err}"))
    }

    async fn put_bytes(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<(), String> {
        if bytes.len() > self.max_object_bytes {
            return Err(format!(
                "S3 put rejected for key '{key}': object size {} bytes exceeds max_object_bytes limit ({} bytes); raise AGISTACK_BACKUP_MAX_OBJECT_BYTES if larger artifacts are required",
                bytes.len(),
                self.max_object_bytes
            ));
        }
        self.store
            .put(key, bytes, content_type)
            .await
            .map_err(|err| format!("S3 put failed for key '{key}': {err}"))
    }

    async fn put_file(
        &self,
        key: &str,
        path: &Path,
        content_type: Option<&str>,
    ) -> Result<u64, String> {
        self.store
            .put_file_bounded(key, path, content_type, self.max_dump_bytes)
            .await
            .map_err(|err| format!("S3 file upload failed for key '{key}': {err}"))
    }

    async fn get_file(&self, key: &str, dest: &Path) -> Result<Option<u64>, String> {
        self.store
            .get_to_file_bounded(key, dest, self.max_dump_bytes)
            .await
            .map_err(|err| format!("S3 file download failed for key '{key}': {err}"))
    }

    async fn delete_key(&self, key: &str) -> Result<(), String> {
        self.store
            .delete(key)
            .await
            .map_err(|err| format!("S3 delete failed for key '{key}': {err}"))
    }
}

/// Normalize an optional S3 key prefix (trimming slashes and rejecting `.`/`..` segments).
pub fn normalize_s3_prefix(prefix: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = prefix else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) {
        return Err("S3 prefix must not contain control characters".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.iter().any(|&seg| seg == "." || seg == "..") {
        return Err(format!(
            "S3 prefix '{raw}' must not contain '.' or '..' path traversal segments"
        ));
    }
    if segments.is_empty() {
        Ok(None)
    } else {
        Ok(Some(segments.join("/")))
    }
}

/// Build the root prefix `<backup-prefix>/<backup-id>` (or `<backup-id>` when prefix is absent).
pub fn backup_root_prefix(backup_prefix: Option<&str>, backup_id: &str) -> Result<String, String> {
    validate_single_segment(backup_id, "backupId")?;
    match normalize_s3_prefix(backup_prefix)? {
        Some(prefix) => Ok(format!("{prefix}/{backup_id}")),
        None => Ok(backup_id.to_string()),
    }
}

/// Return the parent directory prefix of an object key (`None` when at bucket root).
pub fn object_parent_prefix(key: &str) -> Option<&str> {
    let trimmed = key.trim();
    trimmed
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .filter(|p| !p.is_empty())
}

/// Verify that `key` resides under `prefix` at a `/` segment boundary when `prefix` is set.
pub fn ensure_key_under_prefix(key: &str, prefix: Option<&str>, field: &str) -> Result<(), String> {
    let Some(norm) = normalize_s3_prefix(prefix)? else {
        return Ok(());
    };
    let expected = format!("{norm}/");
    if !key.starts_with(&expected) {
        return Err(format!(
            "{field} '{key}' must reside under backup prefix '{expected}'"
        ));
    }
    Ok(())
}

/// Guard `backup-exec` against recursive self-backup when `include_s3_artifacts == true`
/// and source/backup share a bucket with empty or overlapping prefixes.
pub fn validate_backup_s3_prefixes(
    source_bucket: &str,
    source_prefix: Option<&str>,
    backup_bucket: &str,
    backup_prefix: Option<&str>,
    include_s3_artifacts: bool,
) -> Result<(), String> {
    let _ = normalize_s3_prefix(source_prefix)?;
    let _ = normalize_s3_prefix(backup_prefix)?;
    if !include_s3_artifacts {
        return Ok(());
    }
    if source_bucket.trim() != backup_bucket.trim() {
        return Ok(());
    }
    validate_disjoint_s3_prefixes(
        source_bucket,
        source_prefix,
        backup_bucket,
        backup_prefix,
        true,
    )
    .map_err(|err| format!("recursive self-backup guard rejected S3 configuration: {err}"))
}

fn key_resides_under_prefix(key: &str, normalized_prefix: &str) -> bool {
    key == normalized_prefix || key.starts_with(&format!("{normalized_prefix}/"))
}

/// Guard `restore-exec` purge mode against empty source prefix or any overlap with the
/// backup destination prefix, manifest parent prefix, or listed backup object keys.
pub fn validate_restore_purge_safety(
    source_bucket: &str,
    source_prefix: Option<&str>,
    backup_bucket: &str,
    backup_prefix: Option<&str>,
    manifest_key: &str,
    manifest: &BackupManifest,
    purge_before_restore: bool,
) -> Result<(), String> {
    if !purge_before_restore {
        return Ok(());
    }
    validate_disjoint_s3_prefixes(
        source_bucket,
        source_prefix,
        backup_bucket,
        backup_prefix,
        true,
    )?;
    validate_disjoint_s3_prefixes(
        source_bucket,
        source_prefix,
        backup_bucket,
        object_parent_prefix(manifest_key),
        true,
    )?;
    if source_bucket.trim() == backup_bucket.trim() {
        let src_norm = normalize_s3_prefix(source_prefix)?.ok_or_else(|| {
            "purgeS3PrefixBeforeRestore requires a non-empty target S3 keyPrefix".to_string()
        })?;
        if key_resides_under_prefix(&manifest.postgres_dump_key, &src_norm) {
            return Err(format!(
                "purgeS3PrefixBeforeRestore is unsafe: postgresDumpKey '{}' resides inside target prefix '{}'",
                manifest.postgres_dump_key, src_norm
            ));
        }
        for obj in &manifest.s3_objects {
            if key_resides_under_prefix(&obj.backup_key, &src_norm) {
                return Err(format!(
                    "purgeS3PrefixBeforeRestore is unsafe: backup object '{}' resides inside target prefix '{}'",
                    obj.backup_key, src_norm
                ));
            }
        }
    }
    Ok(())
}

/// Copy all source S3 objects under `source_prefix` into `<backup_root>/s3/` computing SHA-256.
pub async fn backup_s3_objects(
    source_store: &dyn ObjectTransferStore,
    backup_store: &dyn ObjectTransferStore,
    source_prefix: Option<&str>,
    backup_root: &str,
) -> Result<Vec<BackupS3Object>, String> {
    let norm_src = normalize_s3_prefix(source_prefix)?;
    let list_prefix = match norm_src {
        Some(ref p) => format!("{p}/"),
        None => String::new(),
    };
    let mut keys = source_store.list_keys(&list_prefix).await?;
    keys.sort();

    let mut copied = Vec::new();
    for full_key in keys {
        if full_key.ends_with('/') {
            continue;
        }
        let relative_key = if list_prefix.is_empty() {
            full_key.clone()
        } else {
            full_key
                .strip_prefix(&list_prefix)
                .ok_or_else(|| {
                    format!("source S3 key '{full_key}' does not start with expected prefix '{list_prefix}'")
                })?
                .to_string()
        };
        validate_relative_object_key(&relative_key, "source S3 relativeKey")?;

        let bytes = source_store
            .get_bytes(&full_key)
            .await?
            .ok_or_else(|| format!("source S3 object '{full_key}' disappeared during backup"))?;
        let sha256 = sha256_bytes_hex(&bytes);
        let byte_len = bytes.len() as u64;
        let backup_key = format!("{backup_root}/s3/{relative_key}");
        backup_store.put_bytes(&backup_key, bytes, None).await?;

        copied.push(BackupS3Object {
            relative_key,
            backup_key,
            sha256,
            bytes: byte_len,
        });
    }
    Ok(copied)
}

/// Verify that every S3 object listed in `objects` exists in `backup_store` and matches SHA-256 + length.
pub async fn verify_backup_s3_objects(
    backup_store: &dyn ObjectTransferStore,
    objects: &[BackupS3Object],
) -> Result<(), String> {
    for obj in objects {
        validate_relative_object_key(&obj.relative_key, "s3Object.relativeKey")?;
        validate_relative_object_key(&obj.backup_key, "s3Object.backupKey")?;
        let bytes = backup_store
            .get_bytes(&obj.backup_key)
            .await?
            .ok_or_else(|| format!("backup S3 object '{}' is missing", obj.backup_key))?;
        verify_payload_checksum(&obj.backup_key, &bytes, obj.bytes, &obj.sha256)?;
    }
    Ok(())
}

pub(crate) fn verify_payload_checksum(
    label: &str,
    bytes: &[u8],
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<(), String> {
    let actual_bytes = bytes.len() as u64;
    if actual_bytes != expected_bytes {
        return Err(format!(
            "checksum size mismatch for '{label}': expected {expected_bytes} bytes, got {actual_bytes}"
        ));
    }
    let actual_sha = sha256_bytes_hex(bytes);
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "SHA-256 checksum mismatch for '{label}': expected {expected_sha256}, got {actual_sha}"
        ));
    }
    Ok(())
}

/// Parameters controlling an S3 restore operation.
pub struct S3RestoreParams<'a> {
    pub source_bucket: &'a str,
    pub source_prefix: Option<&'a str>,
    pub backup_bucket: &'a str,
    pub backup_prefix: Option<&'a str>,
    pub manifest_key: &'a str,
    pub manifest: &'a BackupManifest,
    pub purge_before_restore: bool,
}

/// Summary counts produced by [`restore_s3_objects`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S3RestoreOutcome {
    pub restored_count: u64,
    pub purged_count: u64,
}

/// Restore S3 objects into `source_store` (upsert/merge by default; guarded prefix purge when opted in).
pub async fn restore_s3_objects(
    source_store: &dyn ObjectTransferStore,
    backup_store: &dyn ObjectTransferStore,
    params: &S3RestoreParams<'_>,
) -> Result<S3RestoreOutcome, String> {
    validate_restore_purge_safety(
        params.source_bucket,
        params.source_prefix,
        params.backup_bucket,
        params.backup_prefix,
        params.manifest_key,
        params.manifest,
        params.purge_before_restore,
    )?;

    let norm_src = normalize_s3_prefix(params.source_prefix)?;
    let mut purged_count: u64 = 0;

    if params.purge_before_restore {
        let target_prefix = norm_src.as_deref().ok_or_else(|| {
            "purgeS3PrefixBeforeRestore requires a non-empty target S3 keyPrefix".to_string()
        })?;
        let purge_scope = format!("{target_prefix}/");
        let existing_keys = source_store.list_keys(&purge_scope).await?;
        for key in existing_keys {
            if !key.starts_with(&purge_scope) {
                return Err(format!(
                    "refusing to delete key '{key}' outside validated purge prefix '{purge_scope}'"
                ));
            }
            source_store.delete_key(&key).await?;
            purged_count += 1;
        }
    }

    let mut restored_count: u64 = 0;
    for obj in &params.manifest.s3_objects {
        validate_relative_object_key(&obj.relative_key, "s3Object.relativeKey")?;
        validate_relative_object_key(&obj.backup_key, "s3Object.backupKey")?;
        let bytes = backup_store
            .get_bytes(&obj.backup_key)
            .await?
            .ok_or_else(|| format!("backup S3 object '{}' is missing", obj.backup_key))?;
        verify_payload_checksum(&obj.backup_key, &bytes, obj.bytes, &obj.sha256)?;

        let target_key = match norm_src {
            Some(ref p) => format!("{p}/{}", obj.relative_key),
            None => obj.relative_key.clone(),
        };
        source_store.put_bytes(&target_key, bytes, None).await?;
        restored_count += 1;
    }

    Ok(S3RestoreOutcome {
        restored_count,
        purged_count,
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;

    /// Deterministic in-memory [`ObjectTransferStore`] for unit and orchestration tests.
    pub struct MemoryObjectTransferStore {
        objects: Mutex<BTreeMap<String, Vec<u8>>>,
        limits: TransferLimits,
    }

    impl Default for MemoryObjectTransferStore {
        fn default() -> Self {
            Self::with_limits(TransferLimits::default())
        }
    }

    impl MemoryObjectTransferStore {
        pub fn with_limits(limits: TransferLimits) -> Self {
            Self {
                objects: Mutex::new(BTreeMap::new()),
                limits,
            }
        }

        pub fn seed(&self, key: impl Into<String>, bytes: impl Into<Vec<u8>>) {
            self.objects
                .lock()
                .expect("lock memory store")
                .insert(key.into(), bytes.into());
        }

        pub fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
            self.objects.lock().expect("lock memory store").clone()
        }
    }

    #[async_trait]
    impl ObjectTransferStore for MemoryObjectTransferStore {
        fn max_object_bytes(&self) -> usize {
            self.limits.max_object_bytes
        }

        fn max_dump_bytes(&self) -> u64 {
            self.limits.max_dump_bytes
        }

        async fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String> {
            let guard = self.objects.lock().expect("lock memory store");
            Ok(guard
                .keys()
                .filter(|k| k.starts_with(prefix))
                .cloned()
                .collect())
        }

        async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
            let Some(bytes) = self
                .objects
                .lock()
                .expect("lock memory store")
                .get(key)
                .cloned()
            else {
                return Ok(None);
            };
            if bytes.len() > self.limits.max_object_bytes {
                return Err(format!(
                    "S3 get failed for key '{key}': object size {} bytes exceeds max_object_bytes limit ({} bytes)",
                    bytes.len(),
                    self.limits.max_object_bytes
                ));
            }
            Ok(Some(bytes))
        }

        async fn put_bytes(
            &self,
            key: &str,
            bytes: Vec<u8>,
            _content_type: Option<&str>,
        ) -> Result<(), String> {
            if bytes.len() > self.limits.max_object_bytes {
                return Err(format!(
                    "S3 put rejected for key '{key}': object size {} bytes exceeds max_object_bytes limit ({} bytes)",
                    bytes.len(),
                    self.limits.max_object_bytes
                ));
            }
            self.objects
                .lock()
                .expect("lock memory store")
                .insert(key.to_string(), bytes);
            Ok(())
        }

        async fn put_file(
            &self,
            key: &str,
            path: &Path,
            _content_type: Option<&str>,
        ) -> Result<u64, String> {
            let meta = std::fs::metadata(path).map_err(|e| {
                format!("failed to stat file '{}' for '{key}': {e}", path.display())
            })?;
            if meta.len() > self.limits.max_dump_bytes {
                return Err(format!(
                    "S3 file upload failed for key '{key}': file size {} bytes exceeds max_dump_bytes limit ({} bytes)",
                    meta.len(),
                    self.limits.max_dump_bytes
                ));
            }
            let bytes = std::fs::read(path).map_err(|e| {
                format!("failed to read file '{}' for '{key}': {e}", path.display())
            })?;
            let len = bytes.len() as u64;
            if len > self.limits.max_dump_bytes {
                return Err(format!(
                    "S3 file upload failed for key '{key}': file size {len} bytes exceeds max_dump_bytes limit ({} bytes)",
                    self.limits.max_dump_bytes
                ));
            }
            self.objects
                .lock()
                .expect("lock memory store")
                .insert(key.to_string(), bytes);
            Ok(len)
        }

        async fn get_file(&self, key: &str, dest: &Path) -> Result<Option<u64>, String> {
            let Some(bytes) = self
                .objects
                .lock()
                .expect("lock memory store")
                .get(key)
                .cloned()
            else {
                return Ok(None);
            };
            let len = bytes.len() as u64;
            if len > self.limits.max_dump_bytes {
                return Err(format!(
                    "S3 file download failed for key '{key}': object size {len} bytes exceeds max_dump_bytes limit ({} bytes)",
                    self.limits.max_dump_bytes
                ));
            }
            std::fs::write(dest, &bytes)
                .map_err(|e| format!("failed to write '{}' for '{key}': {e}", dest.display()))?;
            Ok(Some(len))
        }

        async fn delete_key(&self, key: &str) -> Result<(), String> {
            self.objects.lock().expect("lock memory store").remove(key);
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "s3_sync_tests.rs"]
mod tests;
