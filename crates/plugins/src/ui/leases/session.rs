//! A lease never authorizes a client-chosen document, session or digest.
use super::*;
use agistack_runtime::{RuntimeError, SessionInvocation};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct DocumentScope {
    id: String,
    incarnation: String,
}

pub struct UiLeaseRequest<'a> {
    pub plugin_id: &'a str,
    pub scope: &'a str,
    pub entry: &'a str,
    pub expected_lease_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

impl PluginManager {
    pub fn session_ui(&self, id: &str) -> bool {
        self.kernel
            .active_manifest(id)
            .as_ref()
            .is_some_and(agistack_runtime::session_module)
    }

    pub(super) async fn ui_document(
        &self,
        id: &str,
        principal: &PrincipalContext,
        sid: Option<&str>,
    ) -> Result<Option<(DocumentScope, String)>, UiLeaseError> {
        if !self.session_ui(id) {
            return if sid.is_none() {
                Ok(None)
            } else {
                Err(UiLeaseError::Invalid)
            };
        }
        let sid = sid
            .filter(|s| !s.trim().is_empty() && s.len() <= 256)
            .ok_or(UiLeaseError::Invalid)?;
        let port = self
            .kernel
            .session_artifacts()
            .map_err(|_| UiLeaseError::Unavailable)?;
        let (incarnation, pin) = port.pinned(id, principal, sid).await.map_err(|e| match e {
            RuntimeError::PermissionDenied { .. } | RuntimeError::PluginNotFound { .. } => {
                UiLeaseError::Missing
            }
            _ => UiLeaseError::Unavailable,
        })?;
        let digest = pin
            .or_else(|| self.parallel_entry(id).map(|p| p.0))
            .ok_or(UiLeaseError::Missing)?;
        Ok(Some((
            DocumentScope {
                id: sid.into(),
                incarnation,
            },
            digest,
        )))
    }

    pub(super) async fn verify_document(
        &self,
        row: &Lease,
        principal: &PrincipalContext,
    ) -> Result<(), UiLeaseError> {
        let target = self
            .ui_document(
                &row.plugin_id,
                principal,
                row.session.as_ref().map(|s| s.id.as_str()),
            )
            .await?;
        row.validate_session(target.as_ref())
    }

    /// The Wasm adapter rechecks this condition at dispatch, including after
    /// a concurrent publication between route matching and execution.
    pub fn session_route_target(
        &self,
        owner: &UiLeaseOwner,
        key: &str,
        id: &str,
        sid: &str,
        generation: &str,
    ) -> Option<SessionInvocation> {
        let rows = self.ui_leases.read().ok()?;
        let row = rows.get(key)?;
        let scope = row.session.as_ref()?;
        if &row.owner != owner
            || row.plugin_id != id
            || sid != scope.id
            || self.ui_leases.generation(row) != generation
        {
            return None;
        }
        let pin = row.pins.get(id)?;
        if self.parallel_installation(id).as_ref() != Some(&pin.installation) {
            return None;
        }
        Some(SessionInvocation {
            plugin: id.into(),
            session_id: sid.into(),
            incarnation: scope.incarnation.clone(),
            artifact: pin.artifact.clone(),
        })
    }
}

impl Lease {
    pub(super) fn validate_session(
        &self,
        target: Option<&(DocumentScope, String)>,
    ) -> Result<(), UiLeaseError> {
        if self.session.as_ref() != target.map(|(s, _)| s) {
            return Err(UiLeaseError::Missing);
        }
        if let Some((_, artifact)) = target {
            if self
                .pins
                .get(&self.plugin_id)
                .is_none_or(|p| &p.artifact != artifact)
            {
                return Err(UiLeaseError::Conflict);
            }
        }
        Ok(())
    }
}
