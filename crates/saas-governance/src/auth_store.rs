//! Platform identity, session revocation, role binding, and tenant-cluster binding port.
//!
//! Reuses the existing PostgreSQL identity schema (`tenants`, `users`, `memberships`, `api_keys`,
//! `user_sessions`) while adding SaaS lifecycle, revocation, and cluster-binding operations.

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminMembershipDto, AdminSessionSummaryDto, AdminTenantDto, AdminTenantStatus,
    AdminUserDto, ClusterIsolationMode, PlatformRoleDto, TenantClusterBindingDto,
};
use async_trait::async_trait;

use crate::error::GovernanceResult;

/// Verified login credential lookup result from the shared identity store.
#[derive(Debug, Clone)]
pub struct VerifiedIdentity {
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub is_active: bool,
    pub tenant_id: String,
    pub tenant_status: AdminTenantStatus,
    pub tenant_role: String,
    pub platform_role: Option<PlatformRoleDto>,
}

/// Platform role binding record from `platform_role_bindings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformRoleBinding {
    pub user_id: String,
    pub role: PlatformRoleDto,
    pub allowed_namespaces: Vec<String>,
    pub granted_by: String,
    pub granted_at_ms: i64,
}

/// Shared identity, tenant lifecycle, session revocation, and cluster-binding port.
#[async_trait]
pub trait PlatformAuthStore: Send + Sync {
    async fn authenticate(
        &self,
        email: &str,
        password: &str,
        requested_tenant_id: Option<&str>,
    ) -> GovernanceResult<VerifiedIdentity>;

    async fn resolve_active_identity(
        &self,
        user_id: &str,
        tenant_id: &str,
        session_id: &str,
    ) -> GovernanceResult<Option<VerifiedIdentity>>;

    async fn create_session(
        &self,
        user_id: &str,
        tenant_id: &str,
        token_hash: &str,
        expires_at_ms: i64,
    ) -> GovernanceResult<AdminSessionSummaryDto>;

    async fn is_session_active(&self, session_id: &str) -> GovernanceResult<bool>;

    async fn revoke_session(&self, session_id: &str) -> GovernanceResult<bool>;

    async fn revoke_all_user_sessions(&self, user_id: &str) -> GovernanceResult<u64>;

    async fn list_user_sessions(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Vec<AdminSessionSummaryDto>>;

    async fn list_tenants(&self) -> GovernanceResult<Vec<AdminTenantDto>>;

    async fn get_tenant(&self, tenant_id: &str) -> GovernanceResult<Option<AdminTenantDto>>;

    async fn create_tenant(
        &self,
        id: &str,
        name: &str,
        tier: &str,
    ) -> GovernanceResult<AdminTenantDto>;

    async fn update_tenant(
        &self,
        tenant_id: &str,
        name: Option<&str>,
        tier: Option<&str>,
        status: Option<AdminTenantStatus>,
    ) -> GovernanceResult<AdminTenantDto>;

    async fn get_cluster_binding(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Option<TenantClusterBindingDto>>;

    async fn list_cluster_bindings(&self) -> GovernanceResult<Vec<TenantClusterBindingDto>>;

    async fn upsert_cluster_binding(
        &self,
        tenant_id: &str,
        cluster_namespace: &str,
        cluster_name: &str,
        isolation_mode: ClusterIsolationMode,
    ) -> GovernanceResult<TenantClusterBindingDto>;

    async fn list_users(&self, tenant_filter: Option<&str>) -> GovernanceResult<Vec<AdminUserDto>>;

    async fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminUserDto>;

    async fn update_user(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        is_active: Option<bool>,
    ) -> GovernanceResult<AdminUserDto>;

    async fn list_memberships(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminMembershipDto>>;

    async fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminMembershipDto>;

    async fn remove_membership(&self, tenant_id: &str, user_id: &str) -> GovernanceResult<bool>;

    async fn list_api_keys(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminApiKeyDto>>;

    async fn revoke_api_key(&self, tenant_id: &str, key_id: &str) -> GovernanceResult<bool>;

    async fn get_platform_role(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Option<PlatformRoleBinding>>;

    async fn set_platform_role(
        &self,
        user_id: &str,
        role: PlatformRoleDto,
        allowed_namespaces: Vec<String>,
        granted_by: &str,
    ) -> GovernanceResult<PlatformRoleBinding>;

    async fn revoke_platform_role(&self, user_id: &str) -> GovernanceResult<bool>;
}
