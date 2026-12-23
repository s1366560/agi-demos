//! Durable platform audit event and overview summary DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::infra::{ClusterOverviewDto, FreshnessState, OperatorStatusDto};
use crate::resources::ExternalProviderDto;

/// Outcome of an audited platform or tenant operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum PlatformAuditOutcome {
    Allowed,
    Denied,
    Failed,
}

/// Whether an audit event represents a sensitive read access or a state mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum PlatformAuditAccessKind {
    Read,
    Write,
}

/// Durable append-only audit record stored in PostgreSQL `platform_audit_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct PlatformAuditEventDto {
    pub event_id: String,
    #[ts(type = "number")]
    pub occurred_at_ms: i64,
    pub trace_id: String,
    pub actor_user_id: String,
    pub actor_role: String,
    pub actor_tenant_id: String,
    pub target_tenant_id: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub access_kind: PlatformAuditAccessKind,
    pub outcome: PlatformAuditOutcome,
    pub reason: Option<String>,
    #[ts(type = "Record<string, unknown>")]
    pub summary: serde_json::Value,
}

/// Paginated response for `/admin/api/v1/audit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct PlatformAuditQueryResponse {
    pub events: Vec<PlatformAuditEventDto>,
    #[ts(type = "number")]
    pub total: u64,
}

/// Top-level portal posture summary for `/admin/api/v1/overview`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AdminOverviewDto {
    pub scope: String,
    pub freshness: FreshnessState,
    #[ts(type = "number")]
    pub observed_at_ms: i64,
    #[ts(type = "number")]
    pub total_tenants: u64,
    #[ts(type = "number")]
    pub active_tenants: u64,
    #[ts(type = "number")]
    pub suspended_tenants: u64,
    #[ts(type = "number")]
    pub total_users: u64,
    #[ts(type = "number")]
    pub active_reservations: u64,
    #[ts(type = "number")]
    pub active_sandboxes: u64,
    pub operator_status: Option<OperatorStatusDto>,
    pub clusters: Vec<ClusterOverviewDto>,
    pub providers: Vec<ExternalProviderDto>,
    pub recent_audit: Vec<PlatformAuditEventDto>,
}
