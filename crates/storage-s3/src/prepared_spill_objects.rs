//! Immutable object transport for spills in a preauthorized scope.
//!
//! Used directly by [`crate::S3SpillStore`] with optional durable reservation
//! coordination (`SpillReservationLedger` / PG `spill_reservations`).

use agistack_core::{
    agent::spill::MAX_BLOB_BYTES,
    ports::{CoreError, CoreResult},
};
use aws_sdk_s3::{error::SdkError, primitives::ByteStream};

use crate::config::{validate_id, validate_key_prefix};
use crate::S3ObjectStore;

const ROOT: &str = "agistack-spills/v1";

#[derive(Clone)]
pub struct PreparedSpillObjects {
    backend: S3ObjectStore,
    prefix: String,
    max_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PutSpillObject {
    Created,
    Identical,
}

fn failure(reason: impl Into<String>) -> CoreError {
    CoreError::Storage(reason.into())
}

fn map_service_error_status(status: u16, dbg: &str, fallback: &str) -> CoreError {
    if status == 403 || dbg.contains("AccessDenied") {
        failure("S3 spill access denied (403)")
    } else if status == 404 && dbg.contains("NoSuchBucket") {
        failure("S3 spill bucket not found (NoSuchBucket)")
    } else if status >= 500 {
        failure(format!("{fallback} (HTTP {status})"))
    } else {
        failure(fallback)
    }
}

impl PreparedSpillObjects {
    /// Bind four server-owned identities without an extra key prefix.
    pub fn bind_authorized_scope(
        backend: S3ObjectStore,
        tenant: &str,
        project: &str,
        account: &str,
        session: &str,
    ) -> CoreResult<Self> {
        Self::bind_authorized_scope_with_prefix(backend, None, tenant, project, account, session)
    }

    /// Bind four server-owned identities under an optional validated S3 key prefix.
    pub fn bind_authorized_scope_with_prefix(
        backend: S3ObjectStore,
        key_prefix: Option<&str>,
        tenant: &str,
        project: &str,
        account: &str,
        session: &str,
    ) -> CoreResult<Self> {
        for id in [tenant, project, account, session] {
            validate_id(id)?;
        }
        let prefix = match key_prefix {
            Some(raw) => {
                let clean = validate_key_prefix(raw)?;
                format!("{clean}/{ROOT}/{tenant}/{project}/{account}/{session}")
            }
            None => format!("{ROOT}/{tenant}/{project}/{account}/{session}"),
        };
        Ok(Self {
            backend,
            prefix,
            max_bytes: MAX_BLOB_BYTES,
        })
    }

    /// Override maximum allowed object size (strictly clamped to `1..=MAX_BLOB_BYTES`).
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.clamp(1, MAX_BLOB_BYTES);
        self
    }

    pub fn scope_prefix(&self) -> &str {
        &self.prefix
    }

    pub fn object_key(&self, spill: &str) -> CoreResult<String> {
        validate_id(spill)?;
        Ok(format!("{}/{spill}", self.prefix))
    }

    /// One conditional PUT (`If-None-Match: *`). A preexisting key succeeds ONLY
    /// when read-back proves byte-for-byte identity.
    pub async fn put_once(&self, spill: &str, content: &str) -> CoreResult<PutSpillObject> {
        let key = self.object_key(spill)?;
        if content.len() > self.max_bytes {
            return Err(CoreError::Tool(
                "spill text exceeds storage byte limit".into(),
            ));
        }
        match self
            .backend
            .client
            .put_object()
            .bucket(&self.backend.bucket)
            .key(&key)
            .if_none_match("*")
            .content_type("text/plain; charset=utf-8")
            .body(ByteStream::from(content.as_bytes().to_vec()))
            .send()
            .await
        {
            Ok(_) => Ok(PutSpillObject::Created),
            Err(SdkError::ServiceError(context)) if context.raw().status().as_u16() == 412 => {
                match self.read_key(&key).await? {
                    Some(existing) if existing.as_bytes() == content.as_bytes() => {
                        Ok(PutSpillObject::Identical)
                    }
                    _ => Err(failure("immutable spill object conflict")),
                }
            }
            Err(SdkError::ServiceError(context)) => {
                let status = context.raw().status().as_u16();
                let dbg = format!("{:?}", context.err());
                Err(map_service_error_status(
                    status,
                    &dbg,
                    "conditional spill object write unavailable",
                ))
            }
            Err(_) => Err(failure("conditional spill object write unavailable")),
        }
    }

    pub async fn load(&self, spill: &str) -> CoreResult<Option<String>> {
        let key = self.object_key(spill)?;
        self.read_key(&key).await
    }

    pub(crate) async fn read_key(&self, key: &str) -> CoreResult<Option<String>> {
        let mut out = match self
            .backend
            .client
            .get_object()
            .bucket(&self.backend.bucket)
            .key(key)
            .send()
            .await
        {
            Ok(out) => out,
            Err(SdkError::ServiceError(context)) if context.raw().status().as_u16() == 404 => {
                if context.err().is_no_such_key() {
                    return Ok(None);
                }
                let dbg = format!("{:?}", context.err());
                return Err(map_service_error_status(
                    404,
                    &dbg,
                    "spill object read unavailable",
                ));
            }
            Err(SdkError::ServiceError(context)) => {
                let status = context.raw().status().as_u16();
                let dbg = format!("{:?}", context.err());
                return Err(map_service_error_status(
                    status,
                    &dbg,
                    "spill object read unavailable",
                ));
            }
            Err(_) => return Err(failure("spill object read unavailable")),
        };
        if out
            .content_length()
            .is_some_and(|n| n < 0 || n as u64 > self.max_bytes as u64)
        {
            return Err(failure("stored spill exceeds byte limit"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = out
            .body
            .try_next()
            .await
            .map_err(|_| failure("spill object read unavailable"))?
        {
            if chunk.len() > self.max_bytes.saturating_sub(bytes.len()) {
                return Err(failure("stored spill exceeds byte limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| failure("stored spill is not valid UTF-8"))
    }

    /// Delete a single validated spill object inside this scope.
    pub async fn delete(&self, spill: &str) -> CoreResult<()> {
        let key = self.object_key(spill)?;
        self.delete_key(&key).await
    }

    /// Delete a specific key only if it strictly resides under `{self.prefix}/`.
    pub(crate) async fn delete_key(&self, key: &str) -> CoreResult<()> {
        let required_prefix = format!("{}/", self.prefix);
        if !key.starts_with(&required_prefix) {
            return Err(failure(
                "refused to delete S3 spill key outside session scope",
            ));
        }
        match self
            .backend
            .client
            .delete_object()
            .bucket(&self.backend.bucket)
            .key(key)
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
                    "spill object delete unavailable",
                ))
            }
            Err(_) => Err(failure("spill object delete unavailable")),
        }
    }

    /// Delete all objects strictly under `{self.prefix}/` (trailing slash prevents
    /// prefix collision such as `sess-1` matching `sess-10`).
    pub async fn delete_all_in_scope(&self) -> CoreResult<usize> {
        let session_prefix = format!("{}/", self.prefix);
        let mut deleted = 0usize;
        let mut continuation: Option<String> = None;
        loop {
            let mut req = self
                .backend
                .client
                .list_objects_v2()
                .bucket(&self.backend.bucket)
                .prefix(&session_prefix);
            if let Some(token) = &continuation {
                req = req.continuation_token(token);
            }
            let out = match req.send().await {
                Ok(o) => o,
                Err(SdkError::ServiceError(context)) => {
                    let status = context.raw().status().as_u16();
                    let dbg = format!("{:?}", context.err());
                    return Err(map_service_error_status(
                        status,
                        &dbg,
                        "spill object list unavailable",
                    ));
                }
                Err(_) => return Err(failure("spill object list unavailable")),
            };
            for obj in out.contents() {
                if let Some(key) = obj.key() {
                    if key.starts_with(&session_prefix) {
                        self.delete_key(key).await?;
                        deleted += 1;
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
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_SPILL_ID_LEN;

    #[test]
    fn scoped_segments_are_nonempty_canonical_and_bounded() {
        for valid in ["t", "tenant_42", "0-f2a", &"a".repeat(MAX_SPILL_ID_LEN)] {
            assert!(validate_id(valid).is_ok());
        }
        for invalid in [
            "",
            "/",
            "..",
            "t/x",
            "/absolute",
            "space here",
            "x%2fy",
            "x\\y",
            "字",
            &"a".repeat(MAX_SPILL_ID_LEN + 1),
        ] {
            assert!(validate_id(invalid).is_err());
        }
    }
}
