//! A host binds each document store to a single project and feature. The
//! adapter must check the session owner on every read and in the same
//! transaction as each conditional write.
use crate::agent::session::SessionVisibility;
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

/// The generation changes on delete/recreate even if the document revision repeats.
/// A number of zero represents an authorized session without a document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRevision {
    pub generation: i64,
    pub number: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SessionDocument {
    pub revision: SessionRevision,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionDocumentError {
    #[error("session ownership mismatch")]
    Forbidden,
    #[error("session not found")]
    NotFound,
    #[error("session document was concurrently modified")]
    Conflict,
    #[error("session document unavailable")]
    Unavailable,
}

#[async_trait]
pub trait SessionDocumentPort: Send + Sync {
    async fn read(
        &self,
        tenant: &str,
        session_id: &str,
    ) -> Result<SessionDocument, SessionDocumentError>;

    async fn compare_exchange(
        &self,
        tenant: &str,
        session_id: &str,
        expected_revision: SessionRevision,
        value: Value,
    ) -> Result<(), SessionDocumentError>;
}

impl dyn SessionDocumentPort {
    pub async fn read_as<T: DeserializeOwned>(
        &self,
        tenant: &str,
        session_id: &str,
    ) -> Result<(SessionRevision, Option<T>), SessionDocumentError> {
        let doc = self.read(tenant, session_id).await?;
        let value = doc
            .value
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| SessionDocumentError::Unavailable)?;
        Ok((doc.revision, value))
    }

    pub async fn write<T: Serialize + Sync + ?Sized>(
        &self,
        tenant: &str,
        session_id: &str,
        expected_revision: SessionRevision,
        value: &T,
    ) -> Result<(), SessionDocumentError> {
        let value = serde_json::to_value(value).map_err(|_| SessionDocumentError::Unavailable)?;
        self.compare_exchange(tenant, session_id, expected_revision, value)
            .await
    }
}

/// A package never supplies a database key. Legacy purpose names are reserved
/// for compatibility adapters selected by the host.
#[derive(Debug, Clone)]
pub enum DocumentPurpose {
    Binding,
    Legacy(String),
    Plugin(String),
}

#[derive(Debug, Clone)]
pub struct DocumentAddress {
    /// Only a host-authorized platform administrator may omit this filter.
    pub tenant: Option<String>,
    /// The host sets this from the authenticated turn. Ordinary routes,
    /// administrators and legacy adapters may address only tenant sessions.
    pub visibility: SessionVisibility,
    pub session_id: String,
    pub plugin: String,
    pub purpose: DocumentPurpose,
}

impl DocumentAddress {
    pub fn verify_visibility(
        &self,
        stored: &SessionVisibility,
    ) -> Result<(), SessionDocumentError> {
        let valid = match stored {
            SessionVisibility::Tenant => true,
            SessionVisibility::PluginPrivate { plugin_id, user_id } => {
                self.tenant.is_some() && !plugin_id.is_empty() && !user_id.is_empty()
            }
            SessionVisibility::LegacyUnresolved => false,
        };
        if valid && stored == &self.visibility {
            Ok(())
        } else {
            Err(SessionDocumentError::NotFound)
        }
    }

    pub fn storage_key(&self) -> Option<String> {
        match &self.purpose {
            DocumentPurpose::Binding => None,
            DocumentPurpose::Legacy(purpose) => Some(purpose.clone()),
            DocumentPurpose::Plugin(purpose) => Some(format!(
                "plugin:{}:{}:{purpose}",
                self.plugin.len(),
                self.plugin
            )),
        }
    }

    pub fn verify_owner(&self, owner: &str) -> Result<(), SessionDocumentError> {
        if owner.is_empty() || owner == "*" || self.tenant.as_ref().is_some_and(|t| t != owner) {
            return Err(SessionDocumentError::Forbidden);
        }
        Ok(())
    }
}

/// One consistent snapshot of a document, the live session and its package
/// binding. Other purposes share the same binding but not the document revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDocument {
    pub owner: String,
    pub created_at_ms: i64,
    pub revision: SessionRevision,
    pub value: Option<Value>,
    pub artifact: Option<String>,
    pub binding_revision: i64,
}

pub struct DocumentMutation {
    pub revision: SessionRevision,
    pub binding_revision: i64,
    /// Selected by the runtime, never by the document payload.
    pub artifact: Option<String>,
    pub retain: Option<bool>,
    pub value: Value,
}

impl PluginDocument {
    /// Called only while holding the session's transactional writer lock.
    pub fn apply(&mut self, change: DocumentMutation) -> Result<(), SessionDocumentError> {
        if self.revision != change.revision
            || self.binding_revision != change.binding_revision
            || (self.artifact.is_some() && self.artifact != change.artifact)
        {
            return Err(SessionDocumentError::Conflict);
        }
        let next = match change.retain {
            Some(true) => Some(
                change
                    .artifact
                    .filter(|a| !a.is_empty())
                    .ok_or(SessionDocumentError::Forbidden)?,
            ),
            Some(false) => None,
            None => self.artifact.clone(),
        };
        if next != self.artifact {
            self.binding_revision = self
                .binding_revision
                .checked_add(1)
                .ok_or(SessionDocumentError::Unavailable)?;
            self.artifact = next;
        }
        self.value = Some(change.value);
        self.revision.number = self
            .revision
            .number
            .checked_add(1)
            .ok_or(SessionDocumentError::Unavailable)?;
        Ok(())
    }
}

#[async_trait]
pub trait SessionDocumentStore: Send + Sync {
    fn project(&self) -> &str;
    async fn read(&self, address: DocumentAddress) -> Result<PluginDocument, SessionDocumentError>;
    async fn compare_exchange(
        &self,
        address: DocumentAddress,
        change: DocumentMutation,
    ) -> Result<PluginDocument, SessionDocumentError>;
    async fn in_use(&self, plugin: &str, artifact: &str) -> Result<bool, SessionDocumentError>;
}
