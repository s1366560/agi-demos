//! Pluggable storage backend trait for [`crate::TenantUserStore`].
//!
//! Allows the Host identity subsystem to run transparently against either
//! embedded SQLite (Desktop, Headless, ACP, tests) or a distributed backend
//! such as PostgreSQL (stateless multi-replica Cloud deployments).

use crate::auth::{MintedApiKey, TenantRole};
use crate::notification_preferences::NotificationPreference;
use crate::tenant_store::{
    ApiKeySummary, TenantMembershipRecord, TenantRecord, UserRecord, VerifiedApiKey,
};

/// Pluggable persistence backend for multi-tenant identity, memberships,
/// API keys (`as_sk_`), and revocable device tokens (`as_dev_`).
pub trait IdentityBackend: Send + Sync {
    fn ensure_tenant(&self, id: &str, name: &str) -> Result<TenantRecord, String>;

    fn list_tenants(&self) -> Result<Vec<TenantRecord>, String>;

    fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<(UserRecord, TenantMembershipRecord), String>;

    fn bootstrap_admin_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<bool, String>;

    fn authenticate_user(
        &self,
        email: &str,
        password: &str,
        preferred_tenant: Option<&str>,
    ) -> Result<(UserRecord, String, TenantRole), String>;

    fn list_users(&self) -> Result<Vec<UserRecord>, String>;

    fn list_users_for_tenant(&self, tenant_id: &str) -> Result<Vec<UserRecord>, String>;

    fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: TenantRole,
    ) -> Result<TenantMembershipRecord, String>;

    fn get_membership_role(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<TenantRole>, String>;

    fn user_has_superadmin_role(&self, user_id: &str) -> Result<bool, String>;

    fn list_memberships(&self, tenant_id: &str) -> Result<Vec<TenantMembershipRecord>, String>;

    fn mint_tenant_api_key(
        &self,
        tenant_id: &str,
        user_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String>;

    fn mint_device_token(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String>;

    fn verify_api_key(&self, raw_key: &str) -> Option<VerifiedApiKey>;

    fn verify_device_token(&self, raw_token: &str) -> Option<VerifiedApiKey>;

    fn revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String>;

    fn revoke_device_token(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String>;

    fn revoke_device_tokens(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
    ) -> Result<usize, String>;

    fn list_api_keys(&self, tenant_id: &str) -> Result<Vec<ApiKeySummary>, String>;

    fn list_device_tokens_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<ApiKeySummary>, String>;

    fn notification_preferences(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<NotificationPreference>, String>;

    fn set_notification_preference(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
        plugin_id: &str,
        enabled: bool,
        expected_revision: u32,
    ) -> Result<bool, String>;
}
