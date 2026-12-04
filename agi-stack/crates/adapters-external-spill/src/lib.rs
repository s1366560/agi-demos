//! Explicit host-only composition of PostgreSQL spill reservations and S3
//! conditional writes. It is not a tool, authorization service, or runtime
//! registration. A host must also gate the active session reference on reads.

use std::sync::Arc;

use agistack_adapters_postgres::{PgPool, PgSpillReservations, ReservationState};
use agistack_adapters_s3::{prepared_spill_objects::PreparedSpillObjects, S3ObjectStore};
use agistack_core::{agent::spill::SpillStorePort, CoreError, CoreResult};
use async_trait::async_trait;

pub struct AuthorizedSpillSession<'a> {
    pub tenant: &'a str,
    pub project: &'a str,
    pub account: &'a str,
    pub session: &'a str,
    /// Immutable host configuration identity for this bucket/prefix.
    pub storage_namespace: &'a str,
    pub byte_budget: usize,
}

pub struct ExternalSpillStore {
    session: String,
    reservations: PgSpillReservations,
    objects: PreparedSpillObjects,
}

impl ExternalSpillStore {
    /// Construct once for the exact session selected by the trusted host.
    /// Callers may not pair preconstructed objects and reservations for
    /// different scopes. The host must pin the namespace-to-bucket mapping.
    pub fn bind_authorized_session(
        pool: PgPool,
        backend: S3ObjectStore,
        scope: AuthorizedSpillSession<'_>,
    ) -> CoreResult<Self> {
        let objects = PreparedSpillObjects::bind_authorized_scope(
            backend,
            scope.tenant,
            scope.project,
            scope.account,
            scope.session,
        )?;
        let reservations = PgSpillReservations::bind_authorized_scope(
            pool,
            scope.tenant.into(),
            scope.project.into(),
            scope.account.into(),
            scope.storage_namespace.into(),
            scope.byte_budget,
        )?;
        Ok(Self {
            session: scope.session.into(),
            reservations,
            objects,
        })
    }

    fn require_session(&self, session: &str) -> CoreResult<()> {
        if self.session != session {
            return Err(storage("session does not match the host binding"));
        }
        Ok(())
    }
}

fn storage(reason: &str) -> CoreError {
    CoreError::Storage(format!("external spill store: {reason}"))
}

#[async_trait]
impl SpillStorePort for ExternalSpillStore {
    async fn save(&self, session: &str, spill: &str, body: &str) -> CoreResult<()> {
        self.require_session(session)?;
        match self.reservations.reserve(session, spill, body).await? {
            ReservationState::Pending => {
                // On ambiguity the reservation stays pending. An acknowledged
                // conditional create or a retry with verified identical bytes
                // is the only path to a confirmed row.
                self.objects.put_once(spill, body).await?;
                self.reservations
                    .confirm_verified_object(session, spill, body)
                    .await
            }
            ReservationState::Confirmed => {
                // Do not recreate missing confirmed data: it may have been
                // intentionally removed. Fail closed on missing or changed
                // bytes, before a caller can append a journal reference.
                if self.load(session, spill).await?.as_deref() == Some(body) {
                    Ok(())
                } else {
                    Err(storage("confirmed content is missing or different"))
                }
            }
        }
    }

    async fn load(&self, session: &str, spill: &str) -> CoreResult<Option<Arc<str>>> {
        self.require_session(session)?;
        let Some(receipt) = self.reservations.confirmed_identity(session, spill).await? else {
            return Ok(None);
        };
        let body = self
            .objects
            .load(spill)
            .await?
            .ok_or_else(|| storage("confirmed object is missing"))?;
        if !receipt.matches(&body) {
            return Err(storage("confirmed object no longer matches its receipt"));
        }
        Ok(Some(body.into()))
    }
}
