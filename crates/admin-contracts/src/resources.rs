//! External sandbox resources, Operator-managed CubeSandbox deployment, and webhook DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::infra::{ClusterConditionDto, ConfirmSubmissionDto, FreshnessState};

/// Supported pluggable external resource provider kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum ExternalProviderKind {
    CubeSandbox,
    Docker,
    E2bCompat,
    Custom,
}

impl ExternalProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CubeSandbox => "cube_sandbox",
            Self::Docker => "docker",
            Self::E2bCompat => "e2b_compat",
            Self::Custom => "custom",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cube_sandbox" | "cubesandbox" => Some(Self::CubeSandbox),
            "docker" => Some(Self::Docker),
            "e2b_compat" | "e2b" => Some(Self::E2bCompat),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Explicit capability disclosure for an external sandbox provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ProviderCapabilityMatrixDto {
    pub hardware_isolated: bool,
    pub list_templates: bool,
    pub list_instances: bool,
    pub pause_resume: bool,
    pub snapshots: bool,
    pub volumes: bool,
    pub timeout_extend: bool,
    pub egress_rules: bool,
    pub lifecycle_webhooks: bool,
    pub native_multi_tenancy: bool,
}

/// Operator management mode for an `AgiStackCubeSandbox` CR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum CubeSandboxDeployMode {
    OperatorManaged,
    External,
}

/// Status view of an Operator-reconciled `AgiStackCubeSandbox` CR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct CubeSandboxDeploymentDto {
    pub namespace: String,
    pub name: String,
    pub mode: CubeSandboxDeployMode,
    pub freshness: FreshnessState,
    pub phase: String,
    #[ts(type = "number")]
    pub generation: i64,
    #[ts(type = "number | null")]
    pub observed_generation: Option<i64>,
    pub domain: String,
    pub api_endpoint: Option<String>,
    pub proxy_endpoint: Option<String>,
    pub api_replicas_desired: i32,
    pub api_replicas_ready: i32,
    pub master_replicas_ready: i32,
    pub proxy_replicas_ready: i32,
    pub compute_enabled: bool,
    pub compute_ready_nodes: i32,
    pub compute_desired_nodes: i32,
    pub webhook_configured: bool,
    pub conditions: Vec<ClusterConditionDto>,
    #[ts(type = "number")]
    pub observed_at_ms: i64,
}

/// Declarative request to deploy or register CubeSandbox via `AgiStackCubeSandbox` CR.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct CreateCubeSandboxDeploymentRequest {
    pub namespace: String,
    pub name: String,
    pub mode: CubeSandboxDeployMode,
    pub domain: String,
    #[serde(default)]
    pub external_api_url: Option<String>,
    #[serde(default)]
    pub api_replicas: Option<i32>,
    #[serde(default)]
    pub compute_enabled: bool,
    #[serde(default)]
    pub api_key_secret_name: Option<String>,
    #[serde(default)]
    pub webhook_receiver_url: Option<String>,
    pub idempotency_key: String,
}

/// Request to scale or update an Operator-managed `AgiStackCubeSandbox` CR.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UpdateCubeSandboxDeploymentRequest {
    #[serde(default)]
    pub api_replicas: Option<i32>,
    #[serde(default)]
    pub compute_enabled: Option<bool>,
    #[serde(default)]
    pub webhook_receiver_url: Option<String>,
    pub confirm: Option<ConfirmSubmissionDto>,
    pub idempotency_key: String,
}

/// Registered external resource provider record (never exposes plaintext API keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ExternalProviderDto {
    pub provider_id: String,
    pub kind: ExternalProviderKind,
    pub display_name: String,
    pub endpoint_url: String,
    pub domain: Option<String>,
    pub enabled: bool,
    pub has_credentials: bool,
    pub operator_cr_ref: Option<String>,
    pub health_status: String,
    pub freshness: FreshnessState,
    #[ts(type = "number | null")]
    pub last_health_check_ms: Option<i64>,
    pub capabilities: ProviderCapabilityMatrixDto,
    pub limitations_note: String,
}

/// Request to register or update an external resource provider in the portal registry.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct RegisterExternalProviderRequest {
    pub provider_id: String,
    pub kind: ExternalProviderKind,
    pub display_name: String,
    pub endpoint_url: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub operator_cr_ref: Option<String>,
    #[serde(default = "default_true_res")]
    pub enabled: bool,
}

/// Template metadata synchronized from an external provider and bound to tenant access rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ExternalTemplateDto {
    pub provider_id: String,
    pub template_id: String,
    pub alias: Option<String>,
    pub status: String,
    #[ts(type = "number | null")]
    pub vcpu_millis: Option<u64>,
    #[ts(type = "number | null")]
    pub memory_mb: Option<u64>,
    #[ts(type = "number | null")]
    pub disk_mb: Option<u64>,
    pub allowed_tenants: Vec<String>,
    #[ts(type = "number")]
    pub synced_at_ms: i64,
}

/// Tenant ownership attribution classification for a remote sandbox instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum SandboxAttributionStatus {
    Attributed,
    Orphan,
    Drift,
}

/// External sandbox instance tracked in AGI Stack's authoritative ownership ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ExternalSandboxInstanceDto {
    pub provider_id: String,
    pub external_sandbox_id: String,
    pub tenant_id: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub template_id: String,
    pub state: String,
    pub attribution: SandboxAttributionStatus,
    #[ts(type = "number | null")]
    pub vcpu_millis: Option<u64>,
    #[ts(type = "number | null")]
    pub memory_mb: Option<u64>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number")]
    pub last_seen_at_ms: i64,
    #[ts(type = "number | null")]
    pub expires_at_ms: Option<i64>,
}

/// Idempotently persisted webhook delivery receipt from CubeMaster or another provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct WebhookReceiptDto {
    pub receipt_id: String,
    pub provider_id: String,
    pub delivery_id: String,
    pub event_type: String,
    pub external_resource_id: String,
    pub tenant_id: Option<String>,
    pub processed_status: String,
    #[ts(type = "number")]
    pub received_at_ms: i64,
}

/// Summary returned after reconciling remote provider sandboxes against AGI Stack's ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct ReconcileInstancesResponseDto {
    pub provider_id: String,
    #[ts(type = "number")]
    pub remote_count: u64,
    #[ts(type = "number")]
    pub attributed_count: u64,
    #[ts(type = "number")]
    pub orphan_count: u64,
    #[ts(type = "number")]
    pub drift_marked_count: u64,
    #[ts(type = "number")]
    pub reconciled_at_ms: i64,
}

fn default_true_res() -> bool {
    true
}
