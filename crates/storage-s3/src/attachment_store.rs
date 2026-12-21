//! Content-addressed attachment blob storage over [`ObjectStore`] (S3 / MinIO)
//! for multi-replica Cloud deployments.

use std::sync::Arc;

use agistack_core::ports::{CoreError, CoreResult, ObjectStore};
use sha2::{Digest, Sha256};

use crate::config::validate_key_prefix;

/// Maximum attachment payload size (`16 MiB`), matching `SqliteAttachmentStore`.
pub const MAX_S3_ATTACHMENT_BYTES: usize = 16 * 1024 * 1024;

/// Stores and retrieves content-addressed attachment blobs in S3 under
/// `[<key_prefix>/]attachments/<sha256>`.
#[derive(Clone)]
pub struct S3AttachmentBlobStore {
    store: Arc<dyn ObjectStore>,
    key_prefix: Option<String>,
}

/// Canonical alias for the S3 content-addressed attachment store.
pub type S3AttachmentStore = S3AttachmentBlobStore;

impl S3AttachmentBlobStore {
    pub fn new(store: Arc<dyn ObjectStore>, key_prefix: Option<&str>) -> CoreResult<Self> {
        let normalized = match key_prefix.map(str::trim).filter(|s| !s.is_empty()) {
            Some(prefix) => {
                validate_key_prefix(prefix)?;
                Some(prefix.trim_matches('/').to_string())
            }
            None => None,
        };
        Ok(Self {
            store,
            key_prefix: normalized,
        })
    }

    pub fn object_key_for_sha256(&self, sha256: &str) -> CoreResult<String> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::Storage(
                "invalid attachment sha256 digest".into(),
            ));
        }
        Ok(match &self.key_prefix {
            Some(prefix) => format!("{prefix}/attachments/{sha256}"),
            None => format!("attachments/{sha256}"),
        })
    }

    /// Hash `bytes` with SHA-256 and store idempotently in S3 if absent.
    /// Returns `(sha256_hex, object_key)`.
    pub async fn put_blob(&self, bytes: &[u8], content_type: &str) -> CoreResult<(String, String)> {
        if bytes.is_empty() {
            return Err(CoreError::Plan("attachment cannot be empty".into()));
        }
        if bytes.len() > MAX_S3_ATTACHMENT_BYTES {
            return Err(CoreError::Plan(format!(
                "attachment exceeds maximum size of {MAX_S3_ATTACHMENT_BYTES} bytes"
            )));
        }
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let sha256 = hex::encode(hasher.finalize());
        let key = self.object_key_for_sha256(&sha256)?;
        if self.store.stat(&key).await?.is_none() {
            let ct = if content_type.trim().is_empty() {
                "application/octet-stream"
            } else {
                content_type.trim()
            };
            self.store.put(&key, bytes.to_vec(), Some(ct)).await?;
        }
        Ok((sha256, key))
    }

    /// Read an attachment blob from S3 and enforce the hard 16 MiB safety bound.
    pub async fn get_blob(&self, object_key: &str) -> CoreResult<Option<Vec<u8>>> {
        let Some(bytes) = self.store.get(object_key).await? else {
            return Ok(None);
        };
        if bytes.len() > MAX_S3_ATTACHMENT_BYTES {
            return Err(CoreError::Storage(format!(
                "attachment blob '{object_key}' exceeds maximum size of {MAX_S3_ATTACHMENT_BYTES} bytes"
            )));
        }
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_adapters_mem::InMemoryObjectStore;

    #[tokio::test]
    async fn s3_attachment_blob_store_deduplicates_and_roundtrips() {
        let mem = Arc::new(InMemoryObjectStore::new());
        let store = S3AttachmentBlobStore::new(mem.clone(), Some("prod/v2")).unwrap();

        let (sha1, key1) = store.put_blob(b"hello-vision", "image/png").await.unwrap();
        let (sha2, key2) = store.put_blob(b"hello-vision", "image/png").await.unwrap();
        assert_eq!(sha1, sha2);
        assert_eq!(key1, key2);
        assert!(key1.starts_with("prod/v2/attachments/"));
        assert_eq!(
            store.get_blob(&key1).await.unwrap().as_deref(),
            Some(b"hello-vision".as_slice())
        );

        assert!(store.put_blob(&[], "image/png").await.is_err());
        assert!(store.object_key_for_sha256("../escape").is_err());
    }
}
