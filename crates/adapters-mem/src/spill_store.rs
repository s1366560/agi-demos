//! In-memory spill storage with immutable writes under a host-bound scope.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use memstack_core::agent::spill::{validate_spill_key, SpillStorePort, MAX_BLOB_BYTES};
use memstack_core::{CoreError, CoreResult};
use async_trait::async_trait;

const MAX_RETAINED_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 256;

type Scope = [String; 3];
type BlobKey = (Scope, String, String);

#[derive(Default)]
struct Blobs {
    bytes: usize,
    entries: BTreeMap<BlobKey, Arc<str>>,
}

#[derive(Default, Clone)]
pub struct InMemorySpillStorage(Arc<Mutex<Blobs>>);

pub struct InMemorySpillStore {
    scope: Scope,
    storage: InMemorySpillStorage,
}

impl InMemorySpillStorage {
    /// Bind a trusted and previously-authorized host scope. The call path
    /// must not construct this binding from model-supplied identifiers.
    pub fn for_authorized_scope(
        &self,
        tenant: impl Into<String>,
        project: impl Into<String>,
        account: impl Into<String>,
    ) -> CoreResult<InMemorySpillStore> {
        let scope = [tenant.into(), project.into(), account.into()];
        for id in &scope {
            validate_spill_key(id, "scope")?;
        }
        Ok(InMemorySpillStore {
            scope,
            storage: self.clone(),
        })
    }
}

impl InMemorySpillStore {
    fn key(&self, session: &str, spill: &str) -> CoreResult<BlobKey> {
        validate_spill_key(session, spill)?;
        Ok((self.scope.clone(), session.into(), spill.into()))
    }
}

#[async_trait]
impl SpillStorePort for InMemorySpillStore {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        let key = self.key(session_id, spill_id)?;
        if content.len() > MAX_BLOB_BYTES {
            return Err(CoreError::Storage("spill blob byte quota exhausted".into()));
        }
        let mut blobs = self
            .storage
            .0
            .lock()
            .map_err(|_| CoreError::Storage("spill lock poisoned".into()))?;
        if let Some(existing) = blobs.entries.get(&key) {
            return if existing.as_ref() == content {
                Ok(())
            } else {
                Err(CoreError::Storage(
                    "spill identity already has different content".into(),
                ))
            };
        }
        if blobs.entries.len() >= MAX_ENTRIES
            || blobs.bytes.saturating_add(content.len()) > MAX_RETAINED_BYTES
        {
            return Err(CoreError::Storage("spill store quota exhausted".into()));
        }
        blobs.entries.insert(key, Arc::from(content));
        blobs.bytes += content.len();
        Ok(())
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        let key = self.key(session_id, spill_id)?;
        let blobs = self
            .storage
            .0
            .lock()
            .map_err(|_| CoreError::Storage("spill lock poisoned".into()))?;
        Ok(blobs.entries.get(&key).cloned())
    }
}

#[cfg(test)]
mod tests;
