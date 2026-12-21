//! Host-owned, project-bound document authority. Guests can choose only a
//! document name in their own namespace and cannot claim a caller or release.
use agistack_core::ports::session_document::{
    DocumentAddress, DocumentMutation, DocumentPurpose, PluginDocument,
    SessionDocumentError as Error, SessionDocumentStore,
};
use agistack_plugins::PluginManager;
use agistack_runtime::{
    current_session_invocation, EventEnvelope, HostKernel, PermissionGrantTable, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedIdentityPort, SessionArtifactPort, SESSION_DOCUMENT,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};

mod legacy;
pub(crate) use legacy::legacy_document;
#[cfg(test)]
mod tests;

const CAPABILITY: &str = "event:request:host.session.document";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Read {
        session_id: String,
        document: String,
    },
    Cas {
        session_id: String,
        document: String,
        revision: String,
        value: Value,
        retain: Option<bool>,
    },
}

struct Authority {
    store: Arc<dyn SessionDocumentStore>,
    manager: Option<Weak<PluginManager>>,
    permissions: PermissionGrantTable,
    identity: Option<Arc<dyn ScopedIdentityPort>>,
}

pub(crate) fn register(
    manager: &Arc<PluginManager>,
    store: Arc<dyn SessionDocumentStore>,
    identity: Option<Arc<dyn ScopedIdentityPort>>,
) -> RuntimeResult<()> {
    register_authority(
        manager.kernel(),
        store,
        identity,
        Some(Arc::downgrade(manager)),
    )
}

fn register_authority(
    kernel: &HostKernel,
    store: Arc<dyn SessionDocumentStore>,
    identity: Option<Arc<dyn ScopedIdentityPort>>,
    manager: Option<Weak<PluginManager>>,
) -> RuntimeResult<()> {
    let authority = Arc::new(Authority {
        store,
        manager,
        permissions: kernel.permissions().clone(),
        identity,
    });
    kernel.set_session_artifacts(authority.clone())?;
    let bus = kernel.events();
    let effects = kernel.context().effects();
    bus.register_metadata_only("host", &[SESSION_DOCUMENT.to_owned()], effects);
    bus.handle(
        "host",
        SESSION_DOCUMENT,
        Arc::new(move |env| {
            let authority = authority.clone();
            Box::pin(async move {
                Ok(authority
                    .execute(env)
                    .await
                    .unwrap_or_else(|e| json!({"status":status(e)})))
            })
        }),
        effects,
    )
}

fn status(error: Error) -> u16 {
    match error {
        Error::Forbidden => 403,
        Error::NotFound => 404,
        Error::Conflict => 409,
        Error::Unavailable => 503,
    }
}

fn runtime_error(plugin: &str, error: Error) -> RuntimeError {
    match error {
        Error::Forbidden => RuntimeError::PermissionDenied {
            plugin: plugin.into(),
            capability: CAPABILITY.into(),
            reason: "session access denied".into(),
        },
        Error::NotFound => RuntimeError::PluginNotFound {
            plugin: plugin.into(),
        },
        _ => RuntimeError::Other(error.to_string()),
    }
}

fn digest(fields: Value) -> String {
    format!("{:x}", Sha256::digest(fields.to_string().as_bytes()))
}

impl Authority {
    fn authorize(&self, plugin: &str, p: &PrincipalContext, sid: &str) -> Result<bool, Error> {
        if p.tenant_id.trim().is_empty()
            || p.tenant_id == "*"
            || p.user_id.is_empty()
            || sid.trim().is_empty()
            || p.auth_method == "none"
            || p.auth_method == "anonymous"
        {
            return Err(Error::Forbidden);
        }
        self.permissions
            .check_plugin_capability(plugin, &p.tenant_id, CAPABILITY)
            .map_err(|_| Error::Forbidden)?;
        if p.auth_method == "session_tool" {
            if p.user_id != format!("session:{sid}")
                || p.role != "member"
                || p.is_platform_superadmin()
            {
                return Err(Error::Forbidden);
            }
        } else if !matches!(p.auth_method.as_str(), "system" | "local_ipc" | "local_dev") {
            if let Some(authority) = &self.identity {
                let current = authority
                    .principal_for(&p.tenant_id, &p.user_id)
                    .ok_or(Error::Forbidden)?;
                if current.tenant_id != p.tenant_id
                    || current.user_id != p.user_id
                    || current.role != p.role
                {
                    return Err(Error::Forbidden);
                }
            }
        }
        let granted = |permission: &str| {
            self.permissions
                .check_principal_permission(p, permission)
                .is_ok()
        };
        if !granted(&format!("{plugin}:read")) {
            return Err(Error::Forbidden);
        }
        Ok(granted(&format!("{plugin}:write")) && granted("agistack.agent-runtime:write"))
    }

    fn address(
        &self,
        plugin: &str,
        p: &PrincipalContext,
        sid: &str,
        purpose: DocumentPurpose,
    ) -> DocumentAddress {
        DocumentAddress {
            tenant: (!p.is_platform_superadmin()).then(|| p.tenant_id.clone()),
            visibility: if p.auth_method == "session_tool" {
                // authorize() has verified the exact session principal. Both
                // the header-derived owner and its project are checked again
                // by storage at read and conditional write time.
                agistack_harness::event_bridge::turn_visibility(&p.tenant_id, sid)
            } else {
                Default::default()
            },
            plugin: plugin.into(),
            session_id: sid.into(),
            purpose,
        }
    }

    fn incarnation(&self, sid: &str, row: &PluginDocument) -> String {
        digest(json!([
            self.store.project(),
            row.owner,
            sid,
            row.revision.generation
        ]))
    }

    fn revision(&self, key: &DocumentAddress, row: &PluginDocument) -> String {
        digest(json!([
            self.incarnation(&key.session_id, row),
            key.plugin,
            key.storage_key(),
            row.revision.number,
            row.binding_revision
        ]))
    }

    async fn execute(&self, env: EventEnvelope) -> Result<Value, Error> {
        let mut principal = env.to_principal();
        if !env.caller_auth_method.is_empty() {
            principal.auth_method = env.caller_auth_method.clone();
        }
        if principal.is_platform_superadmin() != env.caller_superadmin {
            return Err(Error::Forbidden);
        }
        let plugin = &env.source_plugin;
        let request: Request = serde_json::from_value(env.payload).map_err(|_| Error::Forbidden)?;
        let (sid, document) = match &request {
            Request::Read {
                session_id,
                document,
            }
            | Request::Cas {
                session_id,
                document,
                ..
            } => (session_id, document),
        };
        let context = current_session_invocation().ok_or(Error::Forbidden)?;
        if context.plugin != *plugin
            || context.session_id != *sid
            || context.artifact.is_empty()
            || document.is_empty()
            || document.len() > 128
            || !document
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err(Error::Forbidden);
        }
        let can_write = self.authorize(plugin, &principal, sid)?;
        if matches!(request, Request::Cas { .. }) && !can_write {
            return Err(Error::Forbidden);
        }
        let key = self.address(plugin, &principal, sid, legacy::purpose(plugin, document));
        let mut row = self.store.read(key.clone()).await?;
        if self.incarnation(sid, &row) != context.incarnation
            || row
                .artifact
                .as_ref()
                .is_some_and(|old| old != &context.artifact)
        {
            return Err(Error::Conflict);
        }
        if let Request::Cas {
            revision,
            value,
            retain,
            ..
        } = request
        {
            let guard = match &self.manager {
                Some(weak) => Some(
                    weak.upgrade()
                        .ok_or(Error::Unavailable)?
                        .session_write_guard(plugin, &context.artifact)
                        .await
                        .map_err(|_| Error::Conflict)?,
                ),
                None => None,
            };
            if !self.authorize(plugin, &principal, &key.session_id)? {
                return Err(Error::Forbidden);
            }
            if revision != self.revision(&key, &row) {
                return Err(Error::Conflict);
            }
            let change = DocumentMutation {
                revision: row.revision,
                binding_revision: row.binding_revision,
                value,
                artifact: Some(context.artifact),
                retain,
            };
            let store = Arc::clone(&self.store);
            let address = key.clone();
            // SQLite's blocking write can outlive the caller. Keep the release
            // guard until commit even if the guest times out or disconnects.
            row = tokio::spawn(async move {
                let _guard = guard;
                store.compare_exchange(address, change).await
            })
            .await
            .map_err(|_| Error::Unavailable)??;
        }
        let can_write = self.authorize(plugin, &principal, &key.session_id)?;
        Ok(json!({
            "status": 200,
            "revision": self.revision(&key, &row),
            "value": row.value,
            "artifact": row.artifact,
            "now_ms": chrono::Utc::now().timestamp_millis(),
            "operation_id": uuid::Uuid::new_v4().to_string(),
            "resume_operation_id": agistack_runtime::resume_operation_id(),
            "owner": row.owner,
            "session_created_at_ms": row.created_at_ms,
            "can_write": can_write,
            "can_export_legacy": principal.is_platform_superadmin() && row.owner == principal.tenant_id
        }))
    }
}

#[async_trait]
impl SessionArtifactPort for Authority {
    async fn pinned(
        &self,
        plugin: &str,
        principal: &PrincipalContext,
        sid: &str,
    ) -> RuntimeResult<(String, Option<String>)> {
        let check = || {
            self.authorize(plugin, principal, sid)
                .map_err(|e| runtime_error(plugin, e))
        };
        check()?;
        let key = self.address(plugin, principal, sid, DocumentPurpose::Binding);
        let row = self
            .store
            .read(key)
            .await
            .map_err(|e| runtime_error(plugin, e))?;
        check()?;
        Ok((self.incarnation(sid, &row), row.artifact))
    }
    async fn in_use(&self, plugin: &str, artifact: &str) -> RuntimeResult<bool> {
        self.store
            .in_use(plugin, artifact)
            .await
            .map_err(|e| runtime_error(plugin, e))
    }
}
