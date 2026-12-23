//! PostgreSQL-backed [`TenantGovernanceGuard`] wired into `agistack-host` in Cloud PG mode.
//!
//! Enforces tenant suspension (`tenants.status != 'active'` or missing tenant) and authoritative
//! `concurrent_turns` quota reservations against the shared PostgreSQL governance tables
//! (`0014_saas_admin_governance.sql`) without duplicating identity or quota logic.

use std::sync::Arc;

use agistack_admin_contracts::{AdminTenantStatus, QuotaDimension};
use agistack_api::{GovernanceDenial, TenantGovernanceGuard};
use agistack_saas_governance::{
    GovernanceError, PgPlatformAuthStore, PgQuotaLedger, PlatformAuthStore, QuotaLedger,
    ReserveOutcome, ReserveQuotaInput, DEFAULT_RESERVATION_TTL_MS,
};
use agistack_storage_pg::PgStore;
use async_trait::async_trait;

/// Authoritative Cloud PG governance guard shared by all `agistack-host` replicas.
#[derive(Clone)]
pub struct PgTenantGovernanceGuard {
    auth: PgPlatformAuthStore,
    quota: PgQuotaLedger,
}

impl PgTenantGovernanceGuard {
    pub fn from_pg(pg: &PgStore) -> Arc<dyn TenantGovernanceGuard> {
        let pool = pg.pool().clone();
        Arc::new(Self {
            auth: PgPlatformAuthStore::new(pool.clone()),
            quota: PgQuotaLedger::new(pool),
        })
    }
}

#[async_trait]
impl TenantGovernanceGuard for PgTenantGovernanceGuard {
    async fn ensure_tenant_active(&self, tenant_id: &str) -> Result<(), GovernanceDenial> {
        match self.auth.get_tenant(tenant_id).await {
            Ok(Some(t)) if t.status != AdminTenantStatus::Active => {
                Err(GovernanceDenial::TenantSuspended(format!(
                    "tenant '{tenant_id}' is {}",
                    t.status.as_str()
                )))
            }
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(GovernanceDenial::TenantSuspended(format!(
                "tenant '{tenant_id}' is unavailable"
            ))),
            Err(err) => Err(GovernanceDenial::Unavailable(format!(
                "tenant status check failed: {err}"
            ))),
        }
    }

    async fn reserve_concurrent_turn(
        &self,
        tenant_id: &str,
        resource_ref: &str,
        idempotency_key: &str,
    ) -> Result<String, GovernanceDenial> {
        match self
            .quota
            .reserve(ReserveQuotaInput {
                tenant_id: tenant_id.to_string(),
                dimension: QuotaDimension::ConcurrentTurns,
                amount: 1,
                resource_ref: resource_ref.to_string(),
                idempotency_key: idempotency_key.to_string(),
                ttl_ms: DEFAULT_RESERVATION_TTL_MS,
            })
            .await
        {
            Ok(ReserveOutcome::Reserved(r) | ReserveOutcome::IdempotentReplay(r)) => {
                Ok(r.reservation_id)
            }
            Err(GovernanceError::NotFound(_)) => Err(GovernanceDenial::TenantSuspended(format!(
                "tenant '{tenant_id}' is unavailable"
            ))),
            Err(GovernanceError::QuotaExceeded {
                tenant_id,
                dimension,
                current,
                requested,
                limit,
            }) => Err(GovernanceDenial::QuotaExceeded(format!(
                "tenant '{tenant_id}' exceeded '{}' quota (current={current}, requested={requested}, limit={limit})",
                dimension.as_str()
            ))),
            Err(err) => Err(GovernanceDenial::Unavailable(format!(
                "quota reservation failed: {err}"
            ))),
        }
    }

    async fn release_reservation(&self, reservation_id: &str) {
        let _ = self.quota.release_reservation(reservation_id).await;
    }
}
