//! Session-scoped access for native handlers. PostgreSQL reads a fresh
//! snapshot per operation, including policy checks. Never publish a tentative
//! transition to another handler or fall back to the local cache.
use super::*;
use agistack_core::ports::session_document::{SessionDocumentError as Error, SessionRevision};
use agistack_plugin_sdk::native::{PluginHttpResponse, RuntimeError};

pub(crate) fn http_error(error: Error) -> PluginHttpResponse {
    let status = match error {
        Error::Forbidden => 403,
        Error::NotFound => 404,
        Error::Conflict => 409,
        Error::Unavailable => 503,
    };
    PluginHttpResponse::error(status, error.to_string())
}

pub(crate) fn runtime_error(error: Error) -> RuntimeError {
    if error == Error::Forbidden {
        RuntimeError::PermissionDenied {
            plugin: crate::PLUGIN_ID.to_string(),
            capability: "session:tenant_isolation".into(),
            reason: error.to_string(),
        }
    } else {
        RuntimeError::Other(error.to_string())
    }
}

impl PlanService {
    // Use the same state transitions as SQLite in a request-local scratch
    // service. Only a successful CAS makes the modified copy authoritative.
    async fn snapshot(&self, sid: &str, tenant: &str) -> Result<(SessionRevision, Self), Error> {
        let Some(store) = &self.documents else {
            return Ok((SessionRevision::default(), self.clone()));
        };
        let (revision, row) = store.read_as::<PersistedPlanState>(tenant, sid).await?;
        let service = Self::new();
        if let Some(row) = row {
            if row.session_id != sid || row.plan.as_ref().is_some_and(|doc| doc.session_id != sid) {
                return Err(Error::Unavailable);
            }
            let mut inner = service.inner.write().map_err(|_| Error::Unavailable)?;
            inner.restore(row);
        }
        Ok((revision, service))
    }

    pub(crate) async fn read_mode(&self, sid: &str, tenant: &str) -> Result<ExecutionMode, Error> {
        Ok(self.snapshot(sid, tenant).await?.1.mode(sid))
    }

    pub(crate) async fn read_plan(
        &self,
        sid: &str,
        tenant: &str,
    ) -> Result<Option<PlanDocument>, Error> {
        Ok(self.snapshot(sid, tenant).await?.1.get_plan(sid))
    }

    async fn update<T: Send>(
        &self,
        sid: &str,
        tenant: &str,
        change: impl FnOnce(&Self) -> CoreResult<(T, bool)>,
    ) -> Result<T, Error> {
        let (revision, snapshot) = self.snapshot(sid, tenant).await?;
        let (outcome, changed) = change(&snapshot).map_err(|_| Error::Unavailable)?;
        if let Some(store) = self.documents.as_ref().filter(|_| changed) {
            let row = PersistedPlanState {
                session_id: sid.to_owned(),
                mode: snapshot.mode(sid),
                plan: snapshot.get_plan(sid),
                updated_at_ms: Utc::now().timestamp_millis(),
            };
            store.write(tenant, sid, revision, &row).await?;
        }
        Ok(outcome)
    }

    pub(crate) async fn change_mode(
        &self,
        sid: &str,
        tenant: &str,
        mode: ExecutionMode,
    ) -> Result<bool, Error> {
        self.update(sid, tenant, |service| {
            let written = service.set_mode_for_tenant(sid, tenant, mode)?;
            Ok((written, written))
        })
        .await
    }

    pub(crate) async fn submit(
        &self,
        sid: &str,
        tenant: &str,
        title: String,
        content: String,
    ) -> Result<Option<PlanDocument>, Error> {
        self.update(sid, tenant, |service| {
            let doc = service.submit_plan_for_tenant(sid, tenant, title, content)?;
            let written = doc.is_some();
            Ok((doc, written))
        })
        .await
    }

    pub(crate) async fn settle(
        &self,
        sid: &str,
        tenant: &str,
        version: u32,
        approve: bool,
    ) -> Result<SettlePlanOutcome, Error> {
        self.update(sid, tenant, |service| {
            let outcome = service.settle_plan_for_tenant(sid, tenant, version, approve)?;
            let written = matches!(outcome, SettlePlanOutcome::Settled(_));
            Ok((outcome, written))
        })
        .await
    }
}

impl TodoService {
    pub(crate) async fn read_items(&self, sid: &str, tenant: &str) -> Result<Vec<TodoItem>, Error> {
        match &self.documents {
            Some(store) => Ok(store.read_as(tenant, sid).await?.1.unwrap_or_default()),
            None => Ok(self.list(sid)),
        }
    }

    pub(crate) async fn write_items(
        &self,
        sid: &str,
        tenant: &str,
        items: &[TodoItem],
    ) -> Result<bool, Error> {
        let Some(store) = &self.documents else {
            return self
                .replace_for_tenant(sid, tenant, items.to_vec())
                .map_err(|_| Error::Unavailable);
        };
        let (revision, _) = store.read_as::<Vec<TodoItem>>(tenant, sid).await?;
        store.write(tenant, sid, revision, items).await?;
        Ok(true)
    }
}
