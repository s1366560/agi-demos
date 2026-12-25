//! Tenant, user, membership, API key, and cluster-binding DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::PlatformRoleDto;

/// Lifecycle state of a SaaS tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum AdminTenantStatus {
    Active,
    Suspended,
    Deprovisioning,
}

impl AdminTenantStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Deprovisioning => "deprovisioning",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "suspended" => Some(Self::Suspended),
            "deprovisioning" => Some(Self::Deprovisioning),
            _ => None,
        }
    }
}

/// Multi-tenant cluster isolation tier (decoupled from Kubernetes namespaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum ClusterIsolationMode {
    Shared,
    Dedicated,
}

impl ClusterIsolationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Dedicated => "dedicated",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "shared" => Some(Self::Shared),
            "dedicated" => Some(Self::Dedicated),
            _ => None,
        }
    }
}

/// Explicit binding between a logical SaaS tenant and a Kubernetes `AgiStackCluster`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct TenantClusterBindingDto {
    pub tenant_id: String,
    pub cluster_namespace: String,
    pub cluster_name: String,
    pub isolation_mode: ClusterIsolationMode,
    pub status: String,
    #[ts(type = "number")]
    pub bound_at_ms: i64,
}

/// Request to bind a tenant to a shared or dedicated `AgiStackCluster`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UpsertTenantClusterBindingRequest {
    pub cluster_namespace: String,
    pub cluster_name: String,
    pub isolation_mode: ClusterIsolationMode,
}

/// SaaS tenant summary with lifecycle status, counts, and cluster binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AdminTenantDto {
    pub id: String,
    pub name: String,
    pub status: AdminTenantStatus,
    pub tier: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
    #[ts(type = "number | null")]
    pub suspended_at_ms: Option<i64>,
    #[ts(type = "number")]
    pub member_count: u64,
    #[ts(type = "number")]
    pub active_api_key_count: u64,
    #[ts(type = "number")]
    pub session_count: u64,
    pub cluster_binding: Option<TenantClusterBindingDto>,
}

/// Request to create a new SaaS tenant (platform superadmin only).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct CreateAdminTenantRequest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub cluster_binding: Option<UpsertTenantClusterBindingRequest>,
}

/// Request to update tenant metadata or lifecycle state (suspending requires double-confirm).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UpdateAdminTenantRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub status: Option<AdminTenantStatus>,
    #[serde(default)]
    pub confirm_token: Option<String>,
    #[serde(default)]
    pub confirm_phrase: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// User summary returned by the Admin Portal identity API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AdminUserDto {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub is_active: bool,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    pub platform_role: Option<PlatformRoleDto>,
    pub memberships: Vec<AdminMembershipDto>,
}

/// Request to create a user and initial tenant membership.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct CreateAdminUserRequest {
    pub email: String,
    pub display_name: String,
    pub password: String,
    pub tenant_id: String,
    pub role: String,
}

/// Request to toggle user active status (deactivating revokes active sessions).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct UpdateAdminUserRequest {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_active: Option<bool>,
}

/// Tenant membership record linking a user and tenant role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AdminMembershipDto {
    pub tenant_id: String,
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub role: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

/// Request to assign or update a user's role in a tenant.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AssignAdminMembershipRequest {
    pub user_id: String,
    pub role: String,
}

/// Effective lifecycle status of a tenant API key or device token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub enum AdminApiKeyStatus {
    Active,
    Expired,
    Revoked,
}

impl AdminApiKeyStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "expired" => Some(Self::Expired),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }

    /// Derive authoritative key lifecycle status at `now_ms`, matching
    /// `PgIdentityStore::verify_key_by_hash` (`revoked_at_ms IS NULL AND (expires_at_ms IS NULL OR expires_at_ms > now)`).
    pub const fn derive(
        expires_at_ms: Option<i64>,
        revoked_at_ms: Option<i64>,
        now_ms: i64,
    ) -> Self {
        if revoked_at_ms.is_some() {
            Self::Revoked
        } else if let Some(exp) = expires_at_ms {
            if exp <= now_ms {
                Self::Expired
            } else {
                Self::Active
            }
        } else {
            Self::Active
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Non-secret metadata for a tenant API key or device token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../packages/admin-contracts/src/generated/")]
pub struct AdminApiKeyDto {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub name: String,
    pub key_prefix: String,
    pub role: String,
    pub token_kind: String,
    pub device_id: Option<String>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    #[ts(type = "number | null")]
    pub last_used_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
    #[ts(type = "number | null")]
    pub revoked_at_ms: Option<i64>,
    pub active: bool,
    pub status: AdminApiKeyStatus,
}
