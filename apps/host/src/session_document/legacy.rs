//! Pre-migration signed packages use their original unqualified purpose names.
//! No other plugin can select these keys, even with an identical document name.
use super::*;
const LEGACY_OWNER: &str = "agistack.plan-todo";
use agistack_core::ports::session_document::{
    SessionDocument, SessionDocumentPort, SessionRevision,
};

pub(super) fn purpose(plugin: &str, name: &str) -> DocumentPurpose {
    if plugin == LEGACY_OWNER && matches!(name, "plans" | "todos") {
        DocumentPurpose::Legacy(name.into())
    } else {
        DocumentPurpose::Plugin(name.into())
    }
}

struct Legacy {
    store: Arc<dyn SessionDocumentStore>,
    name: &'static str,
}

pub(crate) fn legacy_document(
    store: Arc<dyn SessionDocumentStore>,
    name: &'static str,
) -> Arc<dyn SessionDocumentPort> {
    Arc::new(Legacy { store, name })
}

impl Legacy {
    fn key(&self, tenant: &str, sid: &str) -> DocumentAddress {
        let plugin = LEGACY_OWNER;
        DocumentAddress {
            tenant: Some(tenant.into()),
            visibility: Default::default(),
            session_id: sid.into(),
            plugin: plugin.into(),
            purpose: purpose(plugin, self.name),
        }
    }
}

#[async_trait]
impl SessionDocumentPort for Legacy {
    async fn read(&self, tenant: &str, sid: &str) -> Result<SessionDocument, Error> {
        let row = self.store.read(self.key(tenant, sid)).await?;
        if row.artifact.is_some() {
            return Err(Error::Conflict);
        }
        Ok(SessionDocument {
            revision: row.revision,
            value: row.value,
        })
    }
    async fn compare_exchange(
        &self,
        tenant: &str,
        sid: &str,
        revision: SessionRevision,
        value: Value,
    ) -> Result<(), Error> {
        let key = self.key(tenant, sid);
        let row = self.store.read(key.clone()).await?;
        self.store
            .compare_exchange(
                key,
                DocumentMutation {
                    revision,
                    binding_revision: row.binding_revision,
                    artifact: None,
                    retain: None,
                    value,
                },
            )
            .await
            .map(|_| ())
    }
}
