//! Immutable object transport for spills in a preauthorized scope.
//!
//! This is deliberately **not** a SpillStorePort or quota authority. A host
//! must reserve per-scope bytes and entries in a durable, coordinated ledger
//! before using this transport for a runtime spill. The host must dedicate
//! this prefix and ensure other writers cannot overwrite or delete its keys.
//! Existing ObjectStore overwrite semantics are unchanged.

use memstack_core::{
    agent::spill::MAX_BLOB_BYTES,
    ports::{CoreError, CoreResult},
};
use aws_sdk_s3::{error::SdkError, primitives::ByteStream};

use super::S3ObjectStore;

const ROOT: &str = "agistack-spills/v1";
const MAX_ID: usize = 128;

#[derive(Clone)]
pub struct PreparedSpillObjects {
    backend: S3ObjectStore,
    prefix: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PutSpillObject {
    Created,
    Identical,
}

fn validate_id(id: &str) -> CoreResult<()> {
    if id.is_empty()
        || id.len() > MAX_ID
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(CoreError::Tool("invalid S3 spill identity".into()));
    }
    Ok(())
}

fn failure(reason: &str) -> CoreError {
    CoreError::Storage(reason.into())
}

impl PreparedSpillObjects {
    /// Bind four server-owned identities. Callers cannot supply a raw key or
    /// detach a session from its tenant/project/account namespace.
    pub fn bind_authorized_scope(
        backend: S3ObjectStore,
        tenant: &str,
        project: &str,
        account: &str,
        session: &str,
    ) -> CoreResult<Self> {
        for id in [tenant, project, account, session] {
            validate_id(id)?;
        }
        Ok(Self {
            backend,
            prefix: format!("{ROOT}/{tenant}/{project}/{account}/{session}"),
        })
    }

    fn key(&self, spill: &str) -> CoreResult<String> {
        validate_id(spill)?;
        Ok(format!("{}/{spill}", self.prefix))
    }

    /// One conditional PUT. A preexisting key is successful only for identical
    /// bytes, not the same size, hash header or ETag supplied by another actor.
    pub async fn put_once(&self, spill: &str, content: &str) -> CoreResult<PutSpillObject> {
        let key = self.key(spill)?;
        if content.len() > MAX_BLOB_BYTES {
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
            // A 409 or uncertain network result is NOT proof of identity.
            // A later caller can retry exactly the same conditional request.
            Err(_) => Err(failure("conditional spill object write unavailable")),
        }
    }

    pub async fn load(&self, spill: &str) -> CoreResult<Option<String>> {
        let key = self.key(spill)?;
        self.read_key(&key).await
    }

    async fn read_key(&self, key: &str) -> CoreResult<Option<String>> {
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
                return Err(failure("spill object read unavailable"));
            }
            Err(_) => return Err(failure("spill object read unavailable")),
        };
        if out
            .content_length()
            .is_some_and(|n| n < 0 || n as u64 > MAX_BLOB_BYTES as u64)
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
            if chunk.len() > MAX_BLOB_BYTES - bytes.len() {
                return Err(failure("stored spill exceeds byte limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| failure("stored spill is not valid UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_segments_are_nonempty_canonical_and_bounded() {
        for valid in ["t", "tenant_42", "0-f2a", &"a".repeat(MAX_ID)] {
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
            &"a".repeat(MAX_ID + 1),
        ] {
            assert!(validate_id(invalid).is_err());
        }
    }
}
