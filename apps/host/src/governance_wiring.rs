//! PostgreSQL-backed governance guard wired into `agistack-host` in Cloud PG mode.
//!
//! Enforces tenant suspension (`tenants.status != 'active'` or missing tenant) across HTTP/WS
//! API routes and authoritative, renewable `concurrent_turns` quota reservations inside
//! [`HarnessRuntime`] against the shared PostgreSQL governance tables
//! (`0014_saas_admin_governance.sql`) without duplicating identity or quota logic.

use std::sync::Arc;

use agistack_admin_contracts::{AdminTenantStatus, QuotaDimension, QuotaReservationState};
use agistack_api::{GovernanceDenial, TenantGovernanceGuard};
use agistack_harness::runtime::{
    HarnessRuntime, TurnQuotaLease, TurnQuotaPort, TurnQuotaRejection,
};
use agistack_saas_governance::{
    GovernanceError, PgPlatformAuthStore, PgQuotaLedger, PlatformAuthStore, QuotaLedger,
    ReserveOutcome, ReserveQuotaInput, DEFAULT_RESERVATION_TTL_MS,
};
use agistack_storage_pg::PgStore;
use async_trait::async_trait;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Authoritative Cloud PG governance guard shared by all `agistack-host` replicas,
/// serving both HTTP/WS tenant status gates and Harness turn concurrency admission.
#[derive(Clone)]
pub struct PgTenantGovernanceGuard {
    auth: PgPlatformAuthStore,
    quota: PgQuotaLedger,
}

impl PgTenantGovernanceGuard {
    pub fn new(pg: &PgStore) -> Arc<Self> {
        let pool = pg.pool().clone();
        Arc::new(Self {
            auth: PgPlatformAuthStore::new(pool.clone()),
            quota: PgQuotaLedger::new(pool),
        })
    }

    pub fn from_pg(pg: &PgStore) -> Arc<dyn TenantGovernanceGuard> {
        Self::new(pg)
    }

    async fn check_tenant_active(&self, tenant_id: &str) -> Result<(), TurnQuotaRejection> {
        match self.auth.get_tenant(tenant_id).await {
            Ok(Some(t)) if t.status != AdminTenantStatus::Active => {
                Err(TurnQuotaRejection::TenantSuspended(format!(
                    "tenant '{tenant_id}' is {}",
                    t.status.as_str()
                )))
            }
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(TurnQuotaRejection::TenantSuspended(format!(
                "tenant '{tenant_id}' is unavailable"
            ))),
            Err(err) => Err(TurnQuotaRejection::Unavailable(format!(
                "tenant status check failed: {err}"
            ))),
        }
    }
}

/// Attach PostgreSQL-backed authoritative [`TurnQuotaPort`] to [`HarnessRuntime`] in Cloud PG mode.
pub fn maybe_attach_turn_quota(builder: HarnessRuntime, pg: Option<&PgStore>) -> HarnessRuntime {
    match pg {
        Some(store) => builder.with_turn_quota(PgTenantGovernanceGuard::new(store)),
        None => builder,
    }
}

#[async_trait]
impl TenantGovernanceGuard for PgTenantGovernanceGuard {
    async fn ensure_tenant_active(&self, tenant_id: &str) -> Result<(), GovernanceDenial> {
        match self.check_tenant_active(tenant_id).await {
            Ok(()) => Ok(()),
            Err(TurnQuotaRejection::TenantSuspended(m)) => {
                Err(GovernanceDenial::TenantSuspended(m))
            }
            Err(TurnQuotaRejection::QuotaExceeded { message, .. }) => {
                Err(GovernanceDenial::QuotaExceeded(message))
            }
            Err(TurnQuotaRejection::LeaseLost(m) | TurnQuotaRejection::Unavailable(m)) => {
                Err(GovernanceDenial::Unavailable(m))
            }
        }
    }
}

#[async_trait]
impl TurnQuotaPort for PgTenantGovernanceGuard {
    async fn reserve_turn(
        &self,
        tenant_id: &str,
        resource_ref: &str,
        idempotency_key: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection> {
        self.check_tenant_active(tenant_id).await?;
        let effective_ttl = if ttl_ms <= 0 {
            DEFAULT_RESERVATION_TTL_MS
        } else {
            ttl_ms
        };
        match self
            .quota
            .reserve(ReserveQuotaInput {
                tenant_id: tenant_id.to_string(),
                dimension: QuotaDimension::ConcurrentTurns,
                amount: 1,
                resource_ref: resource_ref.to_string(),
                idempotency_key: idempotency_key.to_string(),
                ttl_ms: effective_ttl,
            })
            .await
        {
            Ok(ReserveOutcome::Reserved(r) | ReserveOutcome::IdempotentReplay(r)) => {
                // Never treat a historical settled/released/expired reservation receipt
                // as currently valid authorization.
                if r.state != QuotaReservationState::Active || r.lease_expires_at_ms <= now_ms() {
                    return Err(TurnQuotaRejection::LeaseLost(format!(
                        "reservation '{}' is no longer active",
                        r.reservation_id
                    )));
                }
                Ok(TurnQuotaLease {
                    reservation_id: r.reservation_id,
                    lease_expires_at_ms: r.lease_expires_at_ms,
                })
            }
            Err(GovernanceError::NotFound(_)) => Err(TurnQuotaRejection::TenantSuspended(format!(
                "tenant '{tenant_id}' is unavailable"
            ))),
            Err(GovernanceError::QuotaExceeded {
                tenant_id,
                dimension,
                current,
                requested,
                limit,
            }) => Err(TurnQuotaRejection::QuotaExceeded {
                message: format!(
                    "tenant '{tenant_id}' exceeded '{}' quota (current={current}, requested={requested}, limit={limit})",
                    dimension.as_str()
                ),
                limit,
            }),
            Err(GovernanceError::Conflict(msg)) => Err(TurnQuotaRejection::LeaseLost(msg)),
            Err(err) => Err(TurnQuotaRejection::Unavailable(format!(
                "quota reservation failed: {err}"
            ))),
        }
    }

    async fn renew_turn_reservation(
        &self,
        tenant_id: &str,
        reservation_id: &str,
        ttl_ms: i64,
    ) -> Result<TurnQuotaLease, TurnQuotaRejection> {
        self.check_tenant_active(tenant_id).await?;
        match self.quota.renew_reservation(reservation_id, ttl_ms).await {
            Ok(r)
                if r.state == QuotaReservationState::Active && r.lease_expires_at_ms > now_ms() =>
            {
                Ok(TurnQuotaLease {
                    reservation_id: r.reservation_id,
                    lease_expires_at_ms: r.lease_expires_at_ms,
                })
            }
            Ok(r) => Err(TurnQuotaRejection::LeaseLost(format!(
                "renewed reservation '{}' is not active",
                r.reservation_id
            ))),
            Err(GovernanceError::Conflict(msg) | GovernanceError::NotFound(msg)) => {
                Err(TurnQuotaRejection::LeaseLost(msg))
            }
            Err(err) => Err(TurnQuotaRejection::Unavailable(format!(
                "quota renewal failed: {err}"
            ))),
        }
    }

    async fn release_turn_reservation(&self, reservation_id: &str) {
        let _ = self.quota.release_reservation(reservation_id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_admin_contracts::TenantQuotaLimitsDto;
    use agistack_saas_governance::PlatformAuthStore;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL or DATABASE_URL pointing to PostgreSQL"]
    async fn pg_tenant_governance_guard_enforces_renewable_turn_quota_and_rejects_settled_replay() {
        let Ok(url) = std::env::var("TEST_DATABASE_URL").or_else(|_| std::env::var("DATABASE_URL"))
        else {
            return;
        };
        let pg = PgStore::connect(&url, 4).await.expect("connect pg");
        pg.migrate().await.expect("migrate pg");
        let guard = PgTenantGovernanceGuard::new(&pg);
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let tid = format!("tenant-gw-{suffix}");
        guard
            .auth
            .create_tenant(&tid, "GW Test", "standard")
            .await
            .unwrap();
        guard
            .quota
            .upsert_policy(
                &tid,
                0,
                "enforce",
                TenantQuotaLimitsDto {
                    max_concurrent_turns: Some(1),
                    ..Default::default()
                },
                "test-admin",
            )
            .await
            .unwrap();

        let key = format!("turn:{tid}:s1:a1:seg-0");
        let lease = guard
            .reserve_turn(&tid, "session/s1", &key, 2_000)
            .await
            .unwrap();
        let renewed = guard
            .renew_turn_reservation(&tid, &lease.reservation_id, 60_000)
            .await
            .unwrap();
        assert!(renewed.lease_expires_at_ms > lease.lease_expires_at_ms);

        // Concurrency cap 1 blocks a second distinct turn while first is active.
        let over = guard
            .reserve_turn(
                &tid,
                "session/s2",
                &format!("turn:{tid}:s2:a2:seg-0"),
                2_000,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            over,
            TurnQuotaRejection::QuotaExceeded { limit: 1, .. }
        ));

        // Release and verify historical settled receipt replay is REJECTED (never treated as active).
        guard.release_turn_reservation(&lease.reservation_id).await;
        let stale_replay = guard
            .reserve_turn(&tid, "session/s1", &key, 2_000)
            .await
            .unwrap_err();
        assert!(matches!(stale_replay, TurnQuotaRejection::LeaseLost(_)));

        // Suspending tenant blocks both reserve_turn and renew_turn_reservation.
        let fresh = guard
            .reserve_turn(
                &tid,
                "session/s1",
                &format!("turn:{tid}:s1:a1:seg-1"),
                5_000,
            )
            .await
            .unwrap();
        guard
            .auth
            .update_tenant(&tid, None, None, Some(AdminTenantStatus::Suspended))
            .await
            .unwrap();
        assert!(matches!(
            guard
                .renew_turn_reservation(&tid, &fresh.reservation_id, 5_000)
                .await,
            Err(TurnQuotaRejection::TenantSuspended(_))
        ));
        assert!(matches!(
            guard
                .reserve_turn(
                    &tid,
                    "session/s1",
                    &format!("turn:{tid}:s1:a1:seg-2"),
                    5_000
                )
                .await,
            Err(TurnQuotaRejection::TenantSuspended(_))
        ));
        guard.release_turn_reservation(&fresh.reservation_id).await;
        assert_eq!(
            guard
                .quota
                .list_reservations(&tid, true)
                .await
                .unwrap()
                .len(),
            0
        );
    }
}
