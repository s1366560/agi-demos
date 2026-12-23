//! PostgreSQL implementations of [`QuotaLedger`] (using row-locked transactions) and [`PlatformAuditStore`].

use std::collections::BTreeMap;

use agistack_admin_contracts::{
    ClusterIsolationMode, PlatformAuditAccessKind, PlatformAuditEventDto, PlatformAuditOutcome,
    QuotaDimension, QuotaReservationDto, QuotaReservationState, TenantQuotaLimitsDto,
    TenantQuotaPolicyDto, TenantUsageSummaryDto, UsageLedgerEventDto,
};
use async_trait::async_trait;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::audit::{redact_audit_json, AuditQueryFilter, NewAuditEvent, PlatformAuditStore};
use crate::error::{now_ms, GovernanceError, GovernanceResult};
use crate::quota::{
    base_usage_for_dimension, build_usage_summary, limit_for_dimension, AuthoritativeCounters,
    InMemoryQuotaLedger, QuotaLedger, RecordUsageInput, ReserveOutcome, ReserveQuotaInput,
    DEFAULT_RESERVATION_TTL_MS,
};

const THIRTY_DAYS_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;

fn pg_err(ctx: &str, err: sqlx::Error) -> GovernanceError {
    GovernanceError::Storage(format!("{ctx}: {err}"))
}

/// PostgreSQL-backed authoritative [`QuotaLedger`] with transactional `FOR UPDATE` locking.
#[derive(Clone)]
pub struct PgQuotaLedger {
    pool: PgPool,
}

impl PgQuotaLedger {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn fetch_counters_tx(
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: &str,
        now: i64,
    ) -> GovernanceResult<AuthoritativeCounters> {
        let members: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memberships WHERE tenant_id = $1")
                .bind(tenant_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|e| pg_err("count memberships", e))?;
        let api_keys: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM api_keys WHERE tenant_id = $1 AND revoked_at_ms IS NULL",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("count api_keys", e))?;
        let sessions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM session_headers WHERE tenant_id = $1")
                .bind(tenant_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|e| pg_err("count session_headers", e))?;
        let ui_leases: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM client_ui_leases WHERE owner_tenant = $1 AND expires_at_ms > $2",
        )
        .bind(tenant_id)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("count ui_leases", e))?;
        let spill_bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(byte_len), 0)::BIGINT FROM spill_reservations WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("sum spill_reservations", e))?;
        let attachment_bytes: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(byte_size), 0)::BIGINT FROM attachments WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("sum attachments", e))?;
        let sbx_row = sqlx::query(
            "SELECT COUNT(*)::BIGINT AS cnt, \
                    COALESCE(SUM(vcpu_millis), 0)::BIGINT AS vcpu, \
                    COALESCE(SUM(memory_mb), 0)::BIGINT AS mem \
             FROM external_sandbox_instances \
             WHERE tenant_id = $1 AND state IN ('starting', 'running', 'paused')",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("sum active sandboxes", e))?;
        let window_start = now.saturating_sub(THIRTY_DAYS_MS);
        let monthly_model_tokens: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(total_delta), 0)::BIGINT FROM usage_rollups_hourly \
             WHERE tenant_id = $1 AND dimension = 'monthly_model_tokens' AND bucket_start_ms >= $2",
        )
        .bind(tenant_id)
        .bind(window_start)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| pg_err("sum monthly tokens", e))?;
        let iso_raw: Option<String> = sqlx::query_scalar(
            "SELECT isolation_mode FROM tenant_cluster_bindings WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|e| pg_err("lookup isolation_mode", e))?;

        Ok(AuthoritativeCounters {
            members: members.max(0) as u64,
            api_keys: api_keys.max(0) as u64,
            sessions: sessions.max(0) as u64,
            ui_leases: ui_leases.max(0) as u64,
            spill_bytes: spill_bytes.max(0) as u64,
            attachment_bytes: attachment_bytes.max(0) as u64,
            active_sandboxes: sbx_row.get::<i64, _>("cnt").max(0) as u64,
            sandbox_vcpu_millis: sbx_row.get::<i64, _>("vcpu").max(0) as u64,
            sandbox_memory_mb: sbx_row.get::<i64, _>("mem").max(0) as u64,
            monthly_model_tokens: monthly_model_tokens.max(0) as u64,
            isolation_mode: iso_raw.as_deref().and_then(ClusterIsolationMode::parse),
        })
    }
}

#[async_trait]
impl QuotaLedger for PgQuotaLedger {
    async fn get_policy(&self, tenant_id: &str) -> GovernanceResult<TenantQuotaPolicyDto> {
        let row = sqlx::query(
            "SELECT tenant_id, revision, enforcement_mode, limits_json, updated_by, updated_at_ms \
             FROM tenant_quota_policies WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("get quota policy", e))?;
        Ok(match row {
            Some(r) => row_to_policy(r),
            None => InMemoryQuotaLedger::default_policy(tenant_id),
        })
    }

    async fn list_policies(&self) -> GovernanceResult<Vec<TenantQuotaPolicyDto>> {
        let rows = sqlx::query(
            "SELECT tenant_id, revision, enforcement_mode, limits_json, updated_by, updated_at_ms \
             FROM tenant_quota_policies ORDER BY tenant_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list quota policies", e))?;
        Ok(rows.into_iter().map(row_to_policy).collect())
    }

    async fn upsert_policy(
        &self,
        tenant_id: &str,
        expected_revision: u64,
        enforcement_mode: &str,
        limits: TenantQuotaLimitsDto,
        actor: &str,
    ) -> GovernanceResult<TenantQuotaPolicyDto> {
        let mode = enforcement_mode.trim().to_ascii_lowercase();
        if mode != "enforce" && mode != "audit_only" {
            return Err(GovernanceError::Validation(
                "enforcement_mode must be 'enforce' or 'audit_only'".into(),
            ));
        }
        let limits_json = serde_json::to_value(&limits)
            .map_err(|e| GovernanceError::Storage(format!("serialize limits: {e}")))?;
        let now = now_ms();
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM tenant_quota_policies WHERE tenant_id = $1 FOR UPDATE",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| pg_err("lock quota policy", e))?;
        let current_rev = existing.unwrap_or(0).max(0) as u64;
        if current_rev != expected_revision {
            return Err(GovernanceError::Conflict(format!(
                "quota policy revision mismatch for tenant '{tenant_id}': expected {expected_revision}, actual {current_rev}"
            )));
        }
        let next_rev = current_rev + 1;
        if existing.is_some() {
            sqlx::query(
                "UPDATE tenant_quota_policies SET revision = $2, enforcement_mode = $3, limits_json = $4, \
                 updated_by = $5, updated_at_ms = $6 WHERE tenant_id = $1",
            )
            .bind(tenant_id)
            .bind(next_rev as i64)
            .bind(&mode)
            .bind(&limits_json)
            .bind(actor)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(|e| pg_err("update quota policy", e))?;
        } else {
            sqlx::query(
                "INSERT INTO tenant_quota_policies (tenant_id, revision, enforcement_mode, limits_json, updated_by, updated_at_ms) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(tenant_id)
            .bind(next_rev as i64)
            .bind(&mode)
            .bind(&limits_json)
            .bind(actor)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(|e| pg_err("insert quota policy", e))?;
        }
        tx.commit()
            .await
            .map_err(|e| pg_err("commit policy tx", e))?;
        Ok(TenantQuotaPolicyDto {
            tenant_id: tenant_id.to_string(),
            revision: next_rev,
            enforcement_mode: mode,
            limits,
            updated_by: actor.to_string(),
            updated_at_ms: now,
        })
    }

    async fn reserve(&self, input: ReserveQuotaInput) -> GovernanceResult<ReserveOutcome> {
        if input.idempotency_key.trim().is_empty() {
            return Err(GovernanceError::Validation(
                "idempotency_key must be non-empty".into(),
            ));
        }
        let now = now_ms();
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;

        // Serialize per-tenant reservations via advisory xact lock.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(&input.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| pg_err("advisory lock tenant quota", e))?;

        if let Some(row) = sqlx::query(
            "SELECT reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms \
             FROM quota_reservations WHERE idempotency_key = $1",
        )
        .bind(&input.idempotency_key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| pg_err("lookup idempotent reservation", e))?
        {
            let existing = row_to_reservation(row);
            if existing.tenant_id != input.tenant_id
                || existing.dimension != input.dimension
                || existing.amount != input.amount
            {
                return Err(GovernanceError::Conflict(
                    "idempotency_key reused with different reservation parameters".into(),
                ));
            }
            tx.commit().await.map_err(|e| pg_err("commit replay", e))?;
            return Ok(ReserveOutcome::IdempotentReplay(existing));
        }

        // Expire stale active leases for this tenant/dimension before checking limits.
        sqlx::query(
            "UPDATE quota_reservations SET state = 'expired', updated_at_ms = $3 \
             WHERE tenant_id = $1 AND dimension = $2 AND state = 'active' AND lease_expires_at_ms <= $3",
        )
        .bind(&input.tenant_id)
        .bind(input.dimension.as_str())
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| pg_err("expire stale reservations", e))?;

        let policy = sqlx::query(
            "SELECT tenant_id, revision, enforcement_mode, limits_json, updated_by, updated_at_ms \
             FROM tenant_quota_policies WHERE tenant_id = $1",
        )
        .bind(&input.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| pg_err("read tenant policy", e))?
        .map(row_to_policy)
        .unwrap_or_else(|| InMemoryQuotaLedger::default_policy(&input.tenant_id));

        let active_reserved: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM quota_reservations \
             WHERE tenant_id = $1 AND dimension = $2 AND state = 'active'",
        )
        .bind(&input.tenant_id)
        .bind(input.dimension.as_str())
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| pg_err("sum active reservations", e))?;

        let counters = Self::fetch_counters_tx(&mut tx, &input.tenant_id, now).await?;
        let current = base_usage_for_dimension(&counters, input.dimension)
            .saturating_add(active_reserved.max(0) as u64);

        if policy.enforcement_mode == "enforce" {
            if let Some(limit) = limit_for_dimension(&policy.limits, input.dimension) {
                if current.saturating_add(input.amount) > limit {
                    return Err(GovernanceError::QuotaExceeded {
                        tenant_id: input.tenant_id,
                        dimension: input.dimension,
                        current,
                        requested: input.amount,
                        limit,
                    });
                }
            }
        }

        let ttl = if input.ttl_ms <= 0 {
            DEFAULT_RESERVATION_TTL_MS
        } else {
            input.ttl_ms
        };
        let reservation_id = format!("qres_{}", Uuid::new_v4().simple());
        let lease_expires_at_ms = now.saturating_add(ttl);
        sqlx::query(
            "INSERT INTO quota_reservations (reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms, updated_at_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, 'active', $7, $8, $8)",
        )
        .bind(&reservation_id)
        .bind(&input.tenant_id)
        .bind(input.dimension.as_str())
        .bind(input.amount as i64)
        .bind(&input.resource_ref)
        .bind(&input.idempotency_key)
        .bind(lease_expires_at_ms)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| pg_err("insert quota_reservation", e))?;

        tx.commit().await.map_err(|e| pg_err("commit reserve", e))?;
        Ok(ReserveOutcome::Reserved(QuotaReservationDto {
            reservation_id,
            tenant_id: input.tenant_id,
            dimension: input.dimension,
            amount: input.amount,
            resource_ref: input.resource_ref,
            idempotency_key: input.idempotency_key,
            state: QuotaReservationState::Active,
            lease_expires_at_ms,
            created_at_ms: now,
        }))
    }

    async fn commit_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto> {
        let row = sqlx::query(
            "UPDATE quota_reservations SET state = 'committed', updated_at_ms = $2 \
             WHERE reservation_id = $1 AND state = 'active' \
             RETURNING reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms",
        )
        .bind(reservation_id)
        .bind(now_ms())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("commit reservation", e))?;
        if let Some(r) = row {
            return Ok(row_to_reservation(r));
        }
        let existing = sqlx::query(
            "SELECT reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms \
             FROM quota_reservations WHERE reservation_id = $1",
        )
        .bind(reservation_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("fetch reservation", e))?
        .ok_or_else(|| GovernanceError::NotFound(format!("reservation '{reservation_id}'")))?;
        Ok(row_to_reservation(existing))
    }

    async fn release_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto> {
        let row = sqlx::query(
            "UPDATE quota_reservations SET state = 'released', updated_at_ms = $2 \
             WHERE reservation_id = $1 AND state = 'active' \
             RETURNING reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms",
        )
        .bind(reservation_id)
        .bind(now_ms())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("release reservation", e))?;
        if let Some(r) = row {
            return Ok(row_to_reservation(r));
        }
        let existing = sqlx::query(
            "SELECT reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms \
             FROM quota_reservations WHERE reservation_id = $1",
        )
        .bind(reservation_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("fetch reservation", e))?
        .ok_or_else(|| GovernanceError::NotFound(format!("reservation '{reservation_id}'")))?;
        Ok(row_to_reservation(existing))
    }

    async fn list_reservations(
        &self,
        tenant_id: &str,
        active_only: bool,
    ) -> GovernanceResult<Vec<QuotaReservationDto>> {
        let rows = if active_only {
            sqlx::query(
                "SELECT reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms \
                 FROM quota_reservations WHERE tenant_id = $1 AND state = 'active' AND lease_expires_at_ms > $2 \
                 ORDER BY created_at_ms DESC LIMIT 200",
            )
            .bind(tenant_id)
            .bind(now_ms())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| pg_err("list active reservations", e))?
        } else {
            sqlx::query(
                "SELECT reservation_id, tenant_id, dimension, amount, resource_ref, idempotency_key, state, lease_expires_at_ms, created_at_ms \
                 FROM quota_reservations WHERE tenant_id = $1 ORDER BY created_at_ms DESC LIMIT 200",
            )
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| pg_err("list reservations", e))?
        };
        Ok(rows.into_iter().map(row_to_reservation).collect())
    }

    async fn reap_expired_reservations(&self, current_ms: i64) -> GovernanceResult<u64> {
        let res = sqlx::query(
            "UPDATE quota_reservations SET state = 'expired', updated_at_ms = $1 \
             WHERE state = 'active' AND lease_expires_at_ms <= $1",
        )
        .bind(current_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("reap expired reservations", e))?;
        Ok(res.rows_affected())
    }

    async fn record_usage(&self, input: RecordUsageInput) -> GovernanceResult<UsageLedgerEventDto> {
        let now = now_ms();
        let event_id = format!("use_{}", Uuid::new_v4().simple());
        let bucket = (now / HOUR_MS) * HOUR_MS;
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;
        let inserted = sqlx::query(
            "INSERT INTO usage_ledger_events (event_id, tenant_id, user_id, session_id, dimension, delta, unit, provider_id, model_id, resource_ref, idempotency_key, recorded_at_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             ON CONFLICT (idempotency_key) DO NOTHING",
        )
        .bind(&event_id)
        .bind(&input.tenant_id)
        .bind(&input.user_id)
        .bind(&input.session_id)
        .bind(input.dimension.as_str())
        .bind(input.delta)
        .bind(&input.unit)
        .bind(&input.provider_id)
        .bind(&input.model_id)
        .bind(&input.resource_ref)
        .bind(&input.idempotency_key)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| pg_err("insert usage_ledger_events", e))?;
        if inserted.rows_affected() > 0 {
            sqlx::query(
                "INSERT INTO usage_rollups_hourly (tenant_id, dimension, bucket_start_ms, total_delta, updated_at_ms) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (tenant_id, dimension, bucket_start_ms) \
                 DO UPDATE SET total_delta = usage_rollups_hourly.total_delta + EXCLUDED.total_delta, updated_at_ms = EXCLUDED.updated_at_ms",
            )
            .bind(&input.tenant_id)
            .bind(input.dimension.as_str())
            .bind(bucket)
            .bind(input.delta)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(|e| pg_err("upsert usage_rollups_hourly", e))?;
        }
        let row = sqlx::query(
            "SELECT event_id, tenant_id, user_id, session_id, dimension, delta, unit, provider_id, model_id, resource_ref, idempotency_key, recorded_at_ms \
             FROM usage_ledger_events WHERE idempotency_key = $1",
        )
        .bind(&input.idempotency_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| pg_err("select usage_ledger_events", e))?;
        tx.commit().await.map_err(|e| pg_err("commit usage", e))?;
        Ok(row_to_usage_event(row))
    }

    async fn list_usage_ledger(
        &self,
        tenant_id: &str,
        limit: usize,
    ) -> GovernanceResult<Vec<UsageLedgerEventDto>> {
        let rows = sqlx::query(
            "SELECT event_id, tenant_id, user_id, session_id, dimension, delta, unit, provider_id, model_id, resource_ref, idempotency_key, recorded_at_ms \
             FROM usage_ledger_events WHERE tenant_id = $1 ORDER BY recorded_at_ms DESC LIMIT $2",
        )
        .bind(tenant_id)
        .bind(limit.clamp(1, 500) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list usage_ledger_events", e))?;
        Ok(rows.into_iter().map(row_to_usage_event).collect())
    }

    async fn summarize_usage(&self, tenant_id: &str) -> GovernanceResult<TenantUsageSummaryDto> {
        let now = now_ms();
        let policy = self.get_policy(tenant_id).await?;
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;
        let counters = Self::fetch_counters_tx(&mut tx, tenant_id, now).await?;
        let res_rows = sqlx::query(
            "SELECT dimension, COALESCE(SUM(amount), 0)::BIGINT AS total \
             FROM quota_reservations WHERE tenant_id = $1 AND state = 'active' AND lease_expires_at_ms > $2 \
             GROUP BY dimension",
        )
        .bind(tenant_id)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| pg_err("sum active reservations by dim", e))?;
        tx.commit().await.map_err(|e| pg_err("commit summary", e))?;
        let mut active_reserved = BTreeMap::new();
        for r in res_rows {
            if let Some(dim) = QuotaDimension::parse(&r.get::<String, _>("dimension")) {
                active_reserved.insert(dim, r.get::<i64, _>("total").max(0) as u64);
            }
        }
        Ok(build_usage_summary(
            tenant_id,
            &policy,
            &counters,
            &active_reserved,
            now,
        ))
    }

    async fn count_active_reservations_all(&self) -> GovernanceResult<u64> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM quota_reservations WHERE state = 'active' AND lease_expires_at_ms > $1",
        )
        .bind(now_ms())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| pg_err("count active reservations", e))?;
        Ok(cnt.max(0) as u64)
    }
}

/// PostgreSQL-backed durable [`PlatformAuditStore`].
#[derive(Clone)]
pub struct PgPlatformAuditStore {
    pool: PgPool,
}

impl PgPlatformAuditStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PlatformAuditStore for PgPlatformAuditStore {
    async fn record(&self, event: NewAuditEvent) -> GovernanceResult<PlatformAuditEventDto> {
        let event_id = format!("aud_{}", Uuid::new_v4().simple());
        let occurred_at_ms = now_ms();
        let trace_id = if event.trace_id.trim().is_empty() {
            format!("tr_{}", Uuid::new_v4().simple())
        } else {
            event.trace_id
        };
        let summary = redact_audit_json(&event.summary);
        let access_kind_str = match event.access_kind {
            PlatformAuditAccessKind::Read => "read",
            PlatformAuditAccessKind::Write => "write",
        };
        let outcome_str = match event.outcome {
            PlatformAuditOutcome::Allowed => "allowed",
            PlatformAuditOutcome::Denied => "denied",
            PlatformAuditOutcome::Failed => "failed",
        };
        sqlx::query(
            "INSERT INTO platform_audit_events \
             (event_id, occurred_at_ms, trace_id, actor_user_id, actor_role, actor_tenant_id, target_tenant_id, action, resource_type, resource_id, access_kind, outcome, reason, summary_json) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(&event_id)
        .bind(occurred_at_ms)
        .bind(&trace_id)
        .bind(&event.actor_user_id)
        .bind(&event.actor_role)
        .bind(&event.actor_tenant_id)
        .bind(&event.target_tenant_id)
        .bind(&event.action)
        .bind(&event.resource_type)
        .bind(&event.resource_id)
        .bind(access_kind_str)
        .bind(outcome_str)
        .bind(&event.reason)
        .bind(&summary)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("insert platform_audit_events", e))?;
        Ok(PlatformAuditEventDto {
            event_id,
            occurred_at_ms,
            trace_id,
            actor_user_id: event.actor_user_id,
            actor_role: event.actor_role,
            actor_tenant_id: event.actor_tenant_id,
            target_tenant_id: event.target_tenant_id,
            action: event.action,
            resource_type: event.resource_type,
            resource_id: event.resource_id,
            access_kind: event.access_kind,
            outcome: event.outcome,
            reason: event.reason,
            summary,
        })
    }

    async fn query(
        &self,
        filter: &AuditQueryFilter,
    ) -> GovernanceResult<(Vec<PlatformAuditEventDto>, u64)> {
        let access_str = filter.access_kind.map(|k| match k {
            PlatformAuditAccessKind::Read => "read",
            PlatformAuditAccessKind::Write => "write",
        });
        let outcome_str = filter.outcome.map(|o| match o {
            PlatformAuditOutcome::Allowed => "allowed",
            PlatformAuditOutcome::Denied => "denied",
            PlatformAuditOutcome::Failed => "failed",
        });
        let limit = filter.limit.clamp(1, 500) as i64;
        let offset = filter.offset as i64;
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM platform_audit_events \
             WHERE ($1::TEXT IS NULL OR target_tenant_id = $1 OR actor_tenant_id = $1) \
               AND ($2::TEXT IS NULL OR actor_user_id = $2) \
               AND ($3::TEXT IS NULL OR action LIKE ('%' || $3 || '%')) \
               AND ($4::TEXT IS NULL OR access_kind = $4) \
               AND ($5::TEXT IS NULL OR outcome = $5)",
        )
        .bind(&filter.target_tenant_id)
        .bind(&filter.actor_user_id)
        .bind(&filter.action)
        .bind(access_str)
        .bind(outcome_str)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| pg_err("count platform_audit_events", e))?;

        let rows = sqlx::query(
            "SELECT event_id, occurred_at_ms, trace_id, actor_user_id, actor_role, actor_tenant_id, target_tenant_id, action, resource_type, resource_id, access_kind, outcome, reason, summary_json \
             FROM platform_audit_events \
             WHERE ($1::TEXT IS NULL OR target_tenant_id = $1 OR actor_tenant_id = $1) \
               AND ($2::TEXT IS NULL OR actor_user_id = $2) \
               AND ($3::TEXT IS NULL OR action LIKE ('%' || $3 || '%')) \
               AND ($4::TEXT IS NULL OR access_kind = $4) \
               AND ($5::TEXT IS NULL OR outcome = $5) \
             ORDER BY occurred_at_ms DESC LIMIT $6 OFFSET $7",
        )
        .bind(&filter.target_tenant_id)
        .bind(&filter.actor_user_id)
        .bind(&filter.action)
        .bind(access_str)
        .bind(outcome_str)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("query platform_audit_events", e))?;

        let events = rows
            .into_iter()
            .map(|r| PlatformAuditEventDto {
                event_id: r.get("event_id"),
                occurred_at_ms: r.get("occurred_at_ms"),
                trace_id: r.get("trace_id"),
                actor_user_id: r.get("actor_user_id"),
                actor_role: r.get("actor_role"),
                actor_tenant_id: r.get("actor_tenant_id"),
                target_tenant_id: r.get("target_tenant_id"),
                action: r.get("action"),
                resource_type: r.get("resource_type"),
                resource_id: r.get("resource_id"),
                access_kind: match r.get::<String, _>("access_kind").as_str() {
                    "read" => PlatformAuditAccessKind::Read,
                    _ => PlatformAuditAccessKind::Write,
                },
                outcome: match r.get::<String, _>("outcome").as_str() {
                    "denied" => PlatformAuditOutcome::Denied,
                    "failed" => PlatformAuditOutcome::Failed,
                    _ => PlatformAuditOutcome::Allowed,
                },
                reason: r.get("reason"),
                summary: r.get("summary_json"),
            })
            .collect();
        Ok((events, total.max(0) as u64))
    }
}

fn row_to_policy(r: sqlx::postgres::PgRow) -> TenantQuotaPolicyDto {
    let limits_json: serde_json::Value = r.get("limits_json");
    let limits: TenantQuotaLimitsDto = serde_json::from_value(limits_json).unwrap_or_default();
    TenantQuotaPolicyDto {
        tenant_id: r.get("tenant_id"),
        revision: r.get::<i64, _>("revision").max(0) as u64,
        enforcement_mode: r.get("enforcement_mode"),
        limits,
        updated_by: r.get("updated_by"),
        updated_at_ms: r.get("updated_at_ms"),
    }
}

fn row_to_reservation(r: sqlx::postgres::PgRow) -> QuotaReservationDto {
    let state = match r.get::<String, _>("state").as_str() {
        "committed" => QuotaReservationState::Committed,
        "released" => QuotaReservationState::Released,
        "expired" => QuotaReservationState::Expired,
        _ => QuotaReservationState::Active,
    };
    QuotaReservationDto {
        reservation_id: r.get("reservation_id"),
        tenant_id: r.get("tenant_id"),
        dimension: QuotaDimension::parse(&r.get::<String, _>("dimension"))
            .unwrap_or(QuotaDimension::ConcurrentTurns),
        amount: r.get::<i64, _>("amount").max(0) as u64,
        resource_ref: r.get("resource_ref"),
        idempotency_key: r.get("idempotency_key"),
        state,
        lease_expires_at_ms: r.get("lease_expires_at_ms"),
        created_at_ms: r.get("created_at_ms"),
    }
}

fn row_to_usage_event(r: sqlx::postgres::PgRow) -> UsageLedgerEventDto {
    UsageLedgerEventDto {
        event_id: r.get("event_id"),
        tenant_id: r.get("tenant_id"),
        user_id: r.get("user_id"),
        session_id: r.get("session_id"),
        dimension: QuotaDimension::parse(&r.get::<String, _>("dimension"))
            .unwrap_or(QuotaDimension::MonthlyModelTokens),
        delta: r.get("delta"),
        unit: r.get("unit"),
        provider_id: r.get("provider_id"),
        model_id: r.get("model_id"),
        resource_ref: r.get("resource_ref"),
        idempotency_key: r.get("idempotency_key"),
        recorded_at_ms: r.get("recorded_at_ms"),
    }
}
