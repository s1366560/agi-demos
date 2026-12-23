//! Quota policy, authoritative usage metering, reservation, and ledger DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Supported or explicitly unimplemented tenant resource dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum QuotaDimension {
    Members,
    ApiKeys,
    Sessions,
    UiLeases,
    ConcurrentTurns,
    ConcurrentSandboxes,
    StorageBytes,
    MonthlyModelTokens,
    SandboxVcpuMillis,
    SandboxMemoryMb,
    ModelCostUsd,
    TenantClusterCpuMillis,
    TenantClusterMemoryMb,
}

impl QuotaDimension {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Members => "members",
            Self::ApiKeys => "api_keys",
            Self::Sessions => "sessions",
            Self::UiLeases => "ui_leases",
            Self::ConcurrentTurns => "concurrent_turns",
            Self::ConcurrentSandboxes => "concurrent_sandboxes",
            Self::StorageBytes => "storage_bytes",
            Self::MonthlyModelTokens => "monthly_model_tokens",
            Self::SandboxVcpuMillis => "sandbox_vcpu_millis",
            Self::SandboxMemoryMb => "sandbox_memory_mb",
            Self::ModelCostUsd => "model_cost_usd",
            Self::TenantClusterCpuMillis => "tenant_cluster_cpu_millis",
            Self::TenantClusterMemoryMb => "tenant_cluster_memory_mb",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "members" => Some(Self::Members),
            "api_keys" => Some(Self::ApiKeys),
            "sessions" => Some(Self::Sessions),
            "ui_leases" => Some(Self::UiLeases),
            "concurrent_turns" => Some(Self::ConcurrentTurns),
            "concurrent_sandboxes" => Some(Self::ConcurrentSandboxes),
            "storage_bytes" => Some(Self::StorageBytes),
            "monthly_model_tokens" => Some(Self::MonthlyModelTokens),
            "sandbox_vcpu_millis" => Some(Self::SandboxVcpuMillis),
            "sandbox_memory_mb" => Some(Self::SandboxMemoryMb),
            "model_cost_usd" => Some(Self::ModelCostUsd),
            "tenant_cluster_cpu_millis" => Some(Self::TenantClusterCpuMillis),
            "tenant_cluster_memory_mb" => Some(Self::TenantClusterMemoryMb),
            _ => None,
        }
    }
}

/// Truthful disclosure of whether a resource dimension has authoritative backend metering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum QuotaMeteringSupport {
    Authoritative,
    Estimated,
    Unsupported,
}

/// Configurable numeric limits per tenant (None means unbounded for that dimension).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TenantQuotaLimitsDto {
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_members: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_api_keys: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_sessions: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_ui_leases: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_concurrent_turns: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_concurrent_sandboxes: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_storage_bytes: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_monthly_model_tokens: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_sandbox_vcpu_millis: Option<u64>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub max_sandbox_memory_mb: Option<u64>,
}

/// Versioned quota policy for a tenant with optimistic concurrency revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TenantQuotaPolicyDto {
    pub tenant_id: String,
    #[ts(type = "number")]
    pub revision: u64,
    pub enforcement_mode: String,
    pub limits: TenantQuotaLimitsDto,
    pub updated_by: String,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

/// Optimistic-concurrency update payload for a tenant quota policy.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UpdateTenantQuotaRequest {
    #[ts(type = "number")]
    pub expected_revision: u64,
    #[serde(default)]
    pub enforcement_mode: Option<String>,
    pub limits: TenantQuotaLimitsDto,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Single dimension usage and limit snapshot with explicit metering truthfulness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct QuotaUsageItemDto {
    pub dimension: QuotaDimension,
    pub unit: String,
    pub support: QuotaMeteringSupport,
    #[ts(type = "number | null")]
    pub used: Option<u64>,
    #[ts(type = "number")]
    pub reserved: u64,
    #[ts(type = "number | null")]
    pub limit: Option<u64>,
    pub note: String,
}

/// Full usage breakdown for a tenant across all tracked and explicitly unsupported dimensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TenantUsageSummaryDto {
    pub tenant_id: String,
    #[ts(type = "number")]
    pub observed_at_ms: i64,
    pub policy_revision: u64,
    pub items: Vec<QuotaUsageItemDto>,
}

/// Reservation lifecycle status in `quota_reservations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum QuotaReservationState {
    Active,
    Committed,
    Released,
    Expired,
}

/// Atomic reservation record guarding concurrent resource admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct QuotaReservationDto {
    pub reservation_id: String,
    pub tenant_id: String,
    pub dimension: QuotaDimension,
    #[ts(type = "number")]
    pub amount: u64,
    pub resource_ref: String,
    pub idempotency_key: String,
    pub state: QuotaReservationState,
    #[ts(type = "number")]
    pub lease_expires_at_ms: i64,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

/// Append-only authoritative usage ledger entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UsageLedgerEventDto {
    pub event_id: String,
    pub tenant_id: String,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub dimension: QuotaDimension,
    #[ts(type = "number")]
    pub delta: i64,
    pub unit: String,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub resource_ref: String,
    pub idempotency_key: String,
    #[ts(type = "number")]
    pub recorded_at_ms: i64,
}
