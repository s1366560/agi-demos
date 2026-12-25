//! Authoritative tenant quota policy, atomic reservation/commit/release/reap engine,
//! and usage ledger shared between Control Plane (`apps/admin-api`) and Data Plane (`apps/host`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agistack_admin_contracts::{
    ClusterIsolationMode, QuotaDimension, QuotaMeteringSupport, QuotaReservationDto,
    QuotaReservationState, QuotaUsageItemDto, TenantQuotaLimitsDto, TenantQuotaPolicyDto,
    TenantUsageSummaryDto, UsageLedgerEventDto,
};
use async_trait::async_trait;
use uuid::Uuid;

use crate::error::{now_ms, GovernanceError, GovernanceResult};

/// Default reservation lease duration (5 minutes) before crash-recovery reaping.
pub const DEFAULT_RESERVATION_TTL_MS: i64 = 5 * 60 * 1000;

/// Input for atomically reserving quota units before admitting a resource or workload.
#[derive(Debug, Clone)]
pub struct ReserveQuotaInput {
    pub tenant_id: String,
    pub dimension: QuotaDimension,
    pub amount: u64,
    pub resource_ref: String,
    pub idempotency_key: String,
    pub ttl_ms: i64,
}

/// Outcome of an atomic [`QuotaLedger::reserve`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveOutcome {
    Reserved(QuotaReservationDto),
    IdempotentReplay(QuotaReservationDto),
}

/// Input for appending a durable usage event into `usage_ledger_events`.
#[derive(Debug, Clone)]
pub struct RecordUsageInput {
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub dimension: QuotaDimension,
    pub delta: i64,
    pub unit: String,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub resource_ref: String,
    pub idempotency_key: String,
}

/// Authoritative counters collected from storage tables for usage reporting and limit checks.
#[derive(Debug, Clone, Default)]
pub struct AuthoritativeCounters {
    pub members: u64,
    pub api_keys: u64,
    pub sessions: u64,
    pub ui_leases: u64,
    pub spill_bytes: u64,
    pub attachment_bytes: u64,
    pub active_sandboxes: u64,
    pub sandbox_vcpu_millis: u64,
    pub sandbox_memory_mb: u64,
    pub monthly_model_tokens: u64,
    pub isolation_mode: Option<ClusterIsolationMode>,
}

/// Resolve the configured limit for a single [`QuotaDimension`].
pub fn limit_for_dimension(limits: &TenantQuotaLimitsDto, dim: QuotaDimension) -> Option<u64> {
    match dim {
        QuotaDimension::Members => limits.max_members,
        QuotaDimension::ApiKeys => limits.max_api_keys,
        QuotaDimension::Sessions => limits.max_sessions,
        QuotaDimension::UiLeases => limits.max_ui_leases,
        QuotaDimension::ConcurrentTurns => limits.max_concurrent_turns,
        QuotaDimension::ConcurrentSandboxes => limits.max_concurrent_sandboxes,
        QuotaDimension::StorageBytes => limits.max_storage_bytes,
        QuotaDimension::MonthlyModelTokens => limits.max_monthly_model_tokens,
        QuotaDimension::SandboxVcpuMillis => limits.max_sandbox_vcpu_millis,
        QuotaDimension::SandboxMemoryMb => limits.max_sandbox_memory_mb,
        QuotaDimension::ModelCostUsd
        | QuotaDimension::TenantClusterCpuMillis
        | QuotaDimension::TenantClusterMemoryMb => None,
    }
}

/// Build the truthful per-dimension usage summary, explicitly marking unsupported dimensions.
pub fn build_usage_summary(
    tenant_id: &str,
    policy: &TenantQuotaPolicyDto,
    counters: &AuthoritativeCounters,
    active_reserved: &BTreeMap<QuotaDimension, u64>,
    observed_at_ms: i64,
) -> TenantUsageSummaryDto {
    let r = |d: QuotaDimension| *active_reserved.get(&d).unwrap_or(&0);
    let storage_used = counters
        .spill_bytes
        .saturating_add(counters.attachment_bytes);
    let dedicated_note = match counters.isolation_mode {
        Some(ClusterIsolationMode::Dedicated) => {
            "Dedicated cluster physical CPU/memory is governed by Kubernetes ResourceQuota (not yet scraped per tenant)"
        }
        _ => "Shared cluster Pod CPU/memory is physical infrastructure telemetry, not a tenant quota",
    };

    let items = vec![
        QuotaUsageItemDto {
            dimension: QuotaDimension::Members,
            unit: "count".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.members),
            reserved: r(QuotaDimension::Members),
            limit: policy.limits.max_members,
            note: "Authoritative count from memberships".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::ApiKeys,
            unit: "count".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.api_keys),
            reserved: r(QuotaDimension::ApiKeys),
            limit: policy.limits.max_api_keys,
            note: "Authoritative active count from api_keys".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::Sessions,
            unit: "count".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.sessions),
            reserved: r(QuotaDimension::Sessions),
            limit: policy.limits.max_sessions,
            note: "Authoritative count from session_headers".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::UiLeases,
            unit: "count".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.ui_leases),
            reserved: r(QuotaDimension::UiLeases),
            limit: Some(policy.limits.max_ui_leases.unwrap_or(256)),
            note: "Authoritative active count from client_ui_leases (default platform cap 256)"
                .into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::ConcurrentTurns,
            unit: "concurrency".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(r(QuotaDimension::ConcurrentTurns)),
            reserved: r(QuotaDimension::ConcurrentTurns),
            limit: policy.limits.max_concurrent_turns,
            note: "Authoritative active reservations in quota_reservations".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::ConcurrentSandboxes,
            unit: "instances".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.active_sandboxes),
            reserved: r(QuotaDimension::ConcurrentSandboxes),
            limit: policy.limits.max_concurrent_sandboxes,
            note: "Authoritative tenant-attributed instances + in-flight reservations".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::StorageBytes,
            unit: "bytes".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(storage_used),
            reserved: r(QuotaDimension::StorageBytes),
            limit: policy.limits.max_storage_bytes,
            note: "Authoritative sum of spill_reservations + tenant-attributed attachments".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::MonthlyModelTokens,
            unit: "tokens".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.monthly_model_tokens),
            reserved: r(QuotaDimension::MonthlyModelTokens),
            limit: policy.limits.max_monthly_model_tokens,
            note: "Authoritative rolling 30-day sum from usage_ledger_events".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::SandboxVcpuMillis,
            unit: "millicores".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.sandbox_vcpu_millis),
            reserved: r(QuotaDimension::SandboxVcpuMillis),
            limit: policy.limits.max_sandbox_vcpu_millis,
            note: "Authoritative sum of active external sandbox template vCPU specs".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::SandboxMemoryMb,
            unit: "MiB".into(),
            support: QuotaMeteringSupport::Authoritative,
            used: Some(counters.sandbox_memory_mb),
            reserved: r(QuotaDimension::SandboxMemoryMb),
            limit: policy.limits.max_sandbox_memory_mb,
            note: "Authoritative sum of active external sandbox template memory specs".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::ModelCostUsd,
            unit: "usd".into(),
            support: QuotaMeteringSupport::Unsupported,
            used: None,
            reserved: 0,
            limit: None,
            note: "Unsupported: authoritative USD billing ledger is not enabled".into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::TenantClusterCpuMillis,
            unit: "millicores".into(),
            support: QuotaMeteringSupport::Unsupported,
            used: None,
            reserved: 0,
            limit: None,
            note: dedicated_note.into(),
        },
        QuotaUsageItemDto {
            dimension: QuotaDimension::TenantClusterMemoryMb,
            unit: "MiB".into(),
            support: QuotaMeteringSupport::Unsupported,
            used: None,
            reserved: 0,
            limit: None,
            note: dedicated_note.into(),
        },
    ];

    TenantUsageSummaryDto {
        tenant_id: tenant_id.to_string(),
        observed_at_ms,
        policy_revision: policy.revision,
        items,
    }
}

/// Authoritative quota policy, reservation, and usage ledger port.
#[async_trait]
pub trait QuotaLedger: Send + Sync {
    async fn get_policy(&self, tenant_id: &str) -> GovernanceResult<TenantQuotaPolicyDto>;

    async fn list_policies(&self) -> GovernanceResult<Vec<TenantQuotaPolicyDto>>;

    async fn upsert_policy(
        &self,
        tenant_id: &str,
        expected_revision: u64,
        enforcement_mode: &str,
        limits: TenantQuotaLimitsDto,
        actor: &str,
    ) -> GovernanceResult<TenantQuotaPolicyDto>;

    async fn reserve(&self, input: ReserveQuotaInput) -> GovernanceResult<ReserveOutcome>;

    async fn commit_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto>;

    async fn release_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto>;

    async fn renew_reservation(
        &self,
        reservation_id: &str,
        ttl_ms: i64,
    ) -> GovernanceResult<QuotaReservationDto>;

    async fn list_reservations(
        &self,
        tenant_id: &str,
        active_only: bool,
    ) -> GovernanceResult<Vec<QuotaReservationDto>>;

    async fn reap_expired_reservations(&self, current_ms: i64) -> GovernanceResult<u64>;

    async fn record_usage(&self, input: RecordUsageInput) -> GovernanceResult<UsageLedgerEventDto>;

    async fn list_usage_ledger(
        &self,
        tenant_id: &str,
        limit: usize,
    ) -> GovernanceResult<Vec<UsageLedgerEventDto>>;

    async fn summarize_usage(&self, tenant_id: &str) -> GovernanceResult<TenantUsageSummaryDto>;

    async fn count_active_reservations_all(&self) -> GovernanceResult<u64>;
}

pub(crate) const THIRTY_DAYS_MS: i64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Default)]
struct MemQuotaState {
    policies: BTreeMap<String, TenantQuotaPolicyDto>,
    reservations: BTreeMap<String, QuotaReservationDto>,
    idempotency_to_res: BTreeMap<String, String>,
    ledger: Vec<UsageLedgerEventDto>,
    idempotency_to_event: BTreeMap<String, UsageLedgerEventDto>,
    counters: BTreeMap<String, AuthoritativeCounters>,
}

impl MemQuotaState {
    /// Returns authoritative counters for `tenant_id` at `now`, combining any injected
    /// synthetic baseline with the signed rolling 30-day sum of recorded token ledger events.
    fn effective_counters_at(&self, tenant_id: &str, now: i64) -> AuthoritativeCounters {
        let mut counters = self.counters.get(tenant_id).cloned().unwrap_or_default();
        let window_start = now.saturating_sub(THIRTY_DAYS_MS);
        let mut signed_total = i128::from(counters.monthly_model_tokens);
        for ev in &self.ledger {
            if ev.tenant_id == tenant_id
                && ev.dimension == QuotaDimension::MonthlyModelTokens
                && ev.recorded_at_ms >= window_start
            {
                signed_total = signed_total.saturating_add(i128::from(ev.delta));
            }
        }
        counters.monthly_model_tokens = signed_total.clamp(0, i128::from(u64::MAX)) as u64;
        counters
    }
}

/// Thread-safe in-memory [`QuotaLedger`] with strict mutex serialization for deterministic tests
/// and loopback synthetic admin mode.
#[derive(Clone, Default)]
pub struct InMemoryQuotaLedger {
    state: Arc<Mutex<MemQuotaState>>,
}

impl InMemoryQuotaLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_counters(&self, tenant_id: &str, counters: AuthoritativeCounters) {
        if let Ok(mut guard) = self.state.lock() {
            guard.counters.insert(tenant_id.to_string(), counters);
        }
    }

    pub fn default_policy(tenant_id: &str) -> TenantQuotaPolicyDto {
        TenantQuotaPolicyDto {
            tenant_id: tenant_id.to_string(),
            revision: 0,
            enforcement_mode: "enforce".to_string(),
            limits: TenantQuotaLimitsDto::default(),
            updated_by: "system".to_string(),
            updated_at_ms: 0,
        }
    }
}

#[async_trait]
impl QuotaLedger for InMemoryQuotaLedger {
    async fn get_policy(&self, tenant_id: &str) -> GovernanceResult<TenantQuotaPolicyDto> {
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        Ok(guard
            .policies
            .get(tenant_id)
            .cloned()
            .unwrap_or_else(|| Self::default_policy(tenant_id)))
    }

    async fn list_policies(&self) -> GovernanceResult<Vec<TenantQuotaPolicyDto>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        Ok(guard.policies.values().cloned().collect())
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
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let current_rev = guard
            .policies
            .get(tenant_id)
            .map(|p| p.revision)
            .unwrap_or(0);
        if current_rev != expected_revision {
            return Err(GovernanceError::Conflict(format!(
                "quota policy revision mismatch for tenant '{tenant_id}': expected {expected_revision}, actual {current_rev}"
            )));
        }
        let next = TenantQuotaPolicyDto {
            tenant_id: tenant_id.to_string(),
            revision: current_rev + 1,
            enforcement_mode: mode,
            limits,
            updated_by: actor.to_string(),
            updated_at_ms: now_ms(),
        };
        guard.policies.insert(tenant_id.to_string(), next.clone());
        Ok(next)
    }

    async fn reserve(&self, input: ReserveQuotaInput) -> GovernanceResult<ReserveOutcome> {
        if input.idempotency_key.trim().is_empty() {
            return Err(GovernanceError::Validation(
                "idempotency_key must be non-empty".into(),
            ));
        }
        if matches!(
            input.dimension,
            QuotaDimension::ModelCostUsd
                | QuotaDimension::TenantClusterCpuMillis
                | QuotaDimension::TenantClusterMemoryMb
        ) {
            return Err(GovernanceError::Validation(format!(
                "dimension '{:?}' is unsupported for quota reservations",
                input.dimension
            )));
        }
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;

        if let Some(existing_id) = guard.idempotency_to_res.get(&input.idempotency_key) {
            if let Some(existing) = guard.reservations.get(existing_id) {
                if !reservation_matches_input(existing, &input) {
                    return Err(GovernanceError::Conflict(
                        "idempotency_key already used with different reservation parameters".into(),
                    ));
                }
                return Ok(ReserveOutcome::IdempotentReplay(existing.clone()));
            }
        }

        let now = now_ms();
        for res in guard.reservations.values_mut() {
            if res.state == QuotaReservationState::Active && res.lease_expires_at_ms <= now {
                res.state = QuotaReservationState::Expired;
            }
        }

        let policy = guard
            .policies
            .get(&input.tenant_id)
            .cloned()
            .unwrap_or_else(|| Self::default_policy(&input.tenant_id));
        let counters = guard.effective_counters_at(&input.tenant_id, now);

        let active_reserved: u64 = guard
            .reservations
            .values()
            .filter(|r| {
                r.tenant_id == input.tenant_id
                    && r.dimension == input.dimension
                    && r.state == QuotaReservationState::Active
            })
            .map(|r| r.amount)
            .sum();

        let base_used = base_usage_for_dimension(&counters, input.dimension);
        let current = base_used.saturating_add(active_reserved);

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
        let dto = QuotaReservationDto {
            reservation_id: format!("qres_{}", Uuid::new_v4().simple()),
            tenant_id: input.tenant_id,
            dimension: input.dimension,
            amount: input.amount,
            resource_ref: input.resource_ref,
            idempotency_key: input.idempotency_key.clone(),
            state: QuotaReservationState::Active,
            lease_expires_at_ms: now.saturating_add(ttl),
            created_at_ms: now,
        };
        guard
            .idempotency_to_res
            .insert(input.idempotency_key, dto.reservation_id.clone());
        guard
            .reservations
            .insert(dto.reservation_id.clone(), dto.clone());
        Ok(ReserveOutcome::Reserved(dto))
    }

    async fn commit_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let res = guard
            .reservations
            .get_mut(reservation_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("reservation '{reservation_id}'")))?;
        if res.state == QuotaReservationState::Active {
            res.state = QuotaReservationState::Committed;
        }
        Ok(res.clone())
    }

    async fn release_reservation(
        &self,
        reservation_id: &str,
    ) -> GovernanceResult<QuotaReservationDto> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let res = guard
            .reservations
            .get_mut(reservation_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("reservation '{reservation_id}'")))?;
        if res.state == QuotaReservationState::Active {
            res.state = QuotaReservationState::Released;
        }
        Ok(res.clone())
    }

    async fn renew_reservation(
        &self,
        reservation_id: &str,
        ttl_ms: i64,
    ) -> GovernanceResult<QuotaReservationDto> {
        let ttl = if ttl_ms <= 0 {
            DEFAULT_RESERVATION_TTL_MS
        } else {
            ttl_ms
        };
        let now = now_ms();
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let res = guard
            .reservations
            .get_mut(reservation_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("reservation '{reservation_id}'")))?;
        if res.state != QuotaReservationState::Active {
            let label = match res.state {
                QuotaReservationState::Active => "active",
                QuotaReservationState::Committed => "committed",
                QuotaReservationState::Released => "released",
                QuotaReservationState::Expired => "expired",
            };
            return Err(GovernanceError::Conflict(format!(
                "reservation '{reservation_id}' is '{label}' and cannot be renewed"
            )));
        }
        if res.lease_expires_at_ms <= now {
            res.state = QuotaReservationState::Expired;
            return Err(GovernanceError::Conflict(format!(
                "reservation '{reservation_id}' expired and cannot be renewed"
            )));
        }
        res.lease_expires_at_ms = now.saturating_add(ttl);
        Ok(res.clone())
    }

    async fn list_reservations(
        &self,
        tenant_id: &str,
        active_only: bool,
    ) -> GovernanceResult<Vec<QuotaReservationDto>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let now = now_ms();
        let mut out: Vec<QuotaReservationDto> = guard
            .reservations
            .values()
            .filter(|r| {
                r.tenant_id == tenant_id
                    && (!active_only
                        || (r.state == QuotaReservationState::Active
                            && r.lease_expires_at_ms > now))
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(out)
    }

    async fn reap_expired_reservations(&self, current_ms: i64) -> GovernanceResult<u64> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let mut reaped = 0u64;
        for res in guard.reservations.values_mut() {
            if res.state == QuotaReservationState::Active && res.lease_expires_at_ms <= current_ms {
                res.state = QuotaReservationState::Expired;
                reaped += 1;
            }
        }
        Ok(reaped)
    }

    async fn record_usage(&self, input: RecordUsageInput) -> GovernanceResult<UsageLedgerEventDto> {
        if input.idempotency_key.trim().is_empty() {
            return Err(GovernanceError::Validation(
                "usage ledger idempotency_key must be non-empty".into(),
            ));
        }
        let mut guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        if let Some(existing) = guard.idempotency_to_event.get(&input.idempotency_key) {
            if !usage_event_matches_input(existing, &input) {
                return Err(GovernanceError::Conflict(
                    "idempotency_key already used with different usage parameters".into(),
                ));
            }
            return Ok(existing.clone());
        }
        let dto = UsageLedgerEventDto {
            event_id: format!("use_{}", Uuid::new_v4().simple()),
            tenant_id: input.tenant_id.clone(),
            user_id: input.user_id,
            session_id: input.session_id,
            dimension: input.dimension,
            delta: input.delta,
            unit: input.unit,
            provider_id: input.provider_id,
            model_id: input.model_id,
            resource_ref: input.resource_ref,
            idempotency_key: input.idempotency_key.clone(),
            recorded_at_ms: now_ms(),
        };
        guard
            .idempotency_to_event
            .insert(input.idempotency_key, dto.clone());
        guard.ledger.push(dto.clone());
        Ok(dto)
    }

    async fn list_usage_ledger(
        &self,
        tenant_id: &str,
        limit: usize,
    ) -> GovernanceResult<Vec<UsageLedgerEventDto>> {
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let mut rows: Vec<UsageLedgerEventDto> = guard
            .ledger
            .iter()
            .filter(|e| e.tenant_id == tenant_id)
            .cloned()
            .collect();
        rows.sort_by_key(|a| std::cmp::Reverse(a.recorded_at_ms));
        rows.truncate(limit.clamp(1, 500));
        Ok(rows)
    }

    async fn summarize_usage(&self, tenant_id: &str) -> GovernanceResult<TenantUsageSummaryDto> {
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let now = now_ms();
        let policy = guard
            .policies
            .get(tenant_id)
            .cloned()
            .unwrap_or_else(|| Self::default_policy(tenant_id));
        let counters = guard.effective_counters_at(tenant_id, now);
        let mut active_reserved: BTreeMap<QuotaDimension, u64> = BTreeMap::new();
        for res in guard.reservations.values() {
            if res.tenant_id == tenant_id
                && res.state == QuotaReservationState::Active
                && res.lease_expires_at_ms > now
            {
                *active_reserved.entry(res.dimension).or_insert(0) += res.amount;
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
        let guard = self
            .state
            .lock()
            .map_err(|_| GovernanceError::Storage("quota lock poisoned".into()))?;
        let now = now_ms();
        let count = guard
            .reservations
            .values()
            .filter(|r| r.state == QuotaReservationState::Active && r.lease_expires_at_ms > now)
            .count() as u64;
        Ok(count)
    }
}

pub(crate) fn base_usage_for_dimension(
    counters: &AuthoritativeCounters,
    dim: QuotaDimension,
) -> u64 {
    match dim {
        QuotaDimension::Members => counters.members,
        QuotaDimension::ApiKeys => counters.api_keys,
        QuotaDimension::Sessions => counters.sessions,
        QuotaDimension::UiLeases => counters.ui_leases,
        QuotaDimension::ConcurrentTurns => 0,
        QuotaDimension::ConcurrentSandboxes => counters.active_sandboxes,
        QuotaDimension::StorageBytes => counters
            .spill_bytes
            .saturating_add(counters.attachment_bytes),
        QuotaDimension::MonthlyModelTokens => counters.monthly_model_tokens,
        QuotaDimension::SandboxVcpuMillis => counters.sandbox_vcpu_millis,
        QuotaDimension::SandboxMemoryMb => counters.sandbox_memory_mb,
        QuotaDimension::ModelCostUsd
        | QuotaDimension::TenantClusterCpuMillis
        | QuotaDimension::TenantClusterMemoryMb => 0,
    }
}

pub(crate) fn reservation_matches_input(
    existing: &QuotaReservationDto,
    input: &ReserveQuotaInput,
) -> bool {
    existing.tenant_id == input.tenant_id
        && existing.dimension == input.dimension
        && existing.amount == input.amount
        && existing.resource_ref == input.resource_ref
}

pub(crate) fn usage_event_matches_input(
    existing: &UsageLedgerEventDto,
    input: &RecordUsageInput,
) -> bool {
    existing.tenant_id == input.tenant_id
        && existing.user_id == input.user_id
        && existing.session_id == input.session_id
        && existing.dimension == input.dimension
        && existing.delta == input.delta
        && existing.unit == input.unit
        && existing.provider_id == input.provider_id
        && existing.model_id == input.model_id
        && existing.resource_ref == input.resource_ref
}

#[cfg(test)]
#[path = "quota_tests.rs"]
mod signed_delta_tests;
