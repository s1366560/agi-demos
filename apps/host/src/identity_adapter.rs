//! Multi-replica PostgreSQL [`IdentityBackend`] adapter bridging
//! [`agistack_storage_pg::PgIdentityStore`] into [`agistack_vault_auth::TenantUserStore`].
//!
//! Preserves exact `TenantUserStore` input validation, normalization, bcrypt hashing,
//! constant-time SHA-256 key/token verification, and least-privilege role fallback.

use std::sync::Arc;

use agistack_runtime::PrincipalContext;
use agistack_storage_pg::{
    PgApiKeyRow, PgIdentityStore, PgMembershipRow, PgNewApiKey, PgNewDeviceToken, PgTenantRow,
    PgUserRow, TOKEN_KIND_API_KEY, TOKEN_KIND_DEVICE,
};
use agistack_vault_auth::secrets::API_KEY_PREFIX;
use agistack_vault_auth::{
    hash_password, mint_api_key, mint_device_token, sha256_hex, verify_password, ApiKeySummary,
    IdentityBackend, MintedApiKey, TenantMembershipRecord, TenantRecord, TenantRole,
    TenantUserStore, UserRecord, VerifiedApiKey, DEVICE_TOKEN_PREFIX,
};

use crate::storage_adapters::block_on_cloud_io;

/// Bridges [`TenantUserStore`] into [`agistack_runtime::ScopedIdentityPort`] for the Host kernel.
pub(crate) struct HostIdentity {
    pub desktop: bool,
    pub identity: Arc<TenantUserStore>,
}

impl agistack_runtime::ScopedIdentityPort for HostIdentity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        if self.desktop && tenant == "default" && user == "local-owner" {
            return Some(PrincipalContext::local_desktop());
        }
        let role = self.identity.get_membership_role(tenant, user).ok()??;
        Some(PrincipalContext {
            tenant_id: tenant.to_owned(),
            user_id: user.to_owned(),
            email: String::new(),
            role: role.as_str().into(),
            permissions: Default::default(),
            auth_method: "jwt".into(),
        })
    }
}

/// Bridges [`PgIdentityStore`] into [`IdentityBackend`] for stateless Cloud replicas.
#[derive(Clone)]
pub struct PgIdentityBackend {
    store: PgIdentityStore,
}

impl PgIdentityBackend {
    pub fn new(store: PgIdentityStore) -> Self {
        Self { store }
    }
}

fn random_hex_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

fn normalize_tenant_id(id: &str) -> Result<String, String> {
    let clean = id.trim().to_ascii_lowercase();
    if clean.is_empty() || clean.len() > 64 {
        return Err("tenant id must be 1..=64 chars".into());
    }
    Ok(clean)
}

fn normalize_email(email: &str) -> Result<String, String> {
    let clean = email.trim().to_ascii_lowercase();
    if clean.is_empty() || !clean.contains('@') {
        return Err("valid email is required".into());
    }
    Ok(clean)
}

fn validate_password(password: &str) -> Result<(), String> {
    if password.trim().len() < 4 {
        return Err("password must contain at least 4 non-whitespace characters".into());
    }
    Ok(())
}

fn validate_device_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if !(1..=128).contains(&trimmed.len()) {
        return Err("device_id must be 1..=128 characters".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err("device_id contains invalid characters".into());
    }
    Ok(trimmed.to_string())
}

fn map_tenant(row: PgTenantRow) -> TenantRecord {
    TenantRecord {
        id: row.id,
        name: row.name,
        created_at_ms: row.created_at_ms,
    }
}

fn map_user(row: PgUserRow) -> UserRecord {
    UserRecord {
        id: row.id,
        email: row.email,
        display_name: row.display_name,
        created_at_ms: row.created_at_ms,
    }
}

fn map_membership(row: PgMembershipRow) -> TenantMembershipRecord {
    TenantMembershipRecord {
        tenant_id: row.tenant_id,
        user_id: row.user_id,
        email: row.email,
        role: TenantRole::parse(&row.role).unwrap_or(TenantRole::Viewer),
        created_at_ms: row.created_at_ms,
    }
}

fn map_api_key_summary(row: PgApiKeyRow) -> ApiKeySummary {
    ApiKeySummary {
        id: row.id,
        tenant_id: row.tenant_id,
        user_id: row.user_id,
        label: row.name,
        key_prefix: row.key_prefix,
        role: TenantRole::parse(&row.role).unwrap_or(TenantRole::Member),
        created_at_ms: row.created_at_ms,
    }
}

fn map_verified_key(row: PgApiKeyRow) -> VerifiedApiKey {
    VerifiedApiKey {
        id: row.id,
        tenant_id: row.tenant_id,
        user_id: row.user_id,
        role: TenantRole::parse(&row.role).unwrap_or(TenantRole::Member),
        label: row.name,
        token_kind: row.token_kind,
        device_id: row.device_id,
    }
}

impl IdentityBackend for PgIdentityBackend {
    fn ensure_tenant(&self, id: &str, name: &str) -> Result<TenantRecord, String> {
        let clean_id = normalize_tenant_id(id)?;
        let clean_name = if name.trim().is_empty() {
            clean_id.clone()
        } else {
            name.trim().to_string()
        };
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .ensure_tenant(&clean_id, &clean_name)
                .await
                .map(map_tenant)
                .map_err(|e| e.to_string())
        })
    }

    fn list_tenants(&self) -> Result<Vec<TenantRecord>, String> {
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .list_tenants()
                .await
                .map(|rows| rows.into_iter().map(map_tenant).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<(UserRecord, TenantMembershipRecord), String> {
        let clean_email = normalize_email(email)?;
        validate_password(password)?;
        let clean_tenant = normalize_tenant_id(tenant_id)?;
        let password_hash = hash_password(password).map_err(|e| format!("hash password: {e}"))?;
        let user_id = format!("usr-{}", random_hex_suffix());
        let display = if display_name.trim().is_empty() {
            clean_email.clone()
        } else {
            display_name.trim().to_string()
        };
        let role_str = role.as_str().to_string();
        let store = self.store.clone();
        block_on_cloud_io(async move {
            let (user, mem) = store
                .create_user_with_membership(
                    &user_id,
                    &clean_email,
                    &password_hash,
                    &display,
                    &clean_tenant,
                    &role_str,
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok((map_user(user), map_membership(mem)))
        })
    }

    fn bootstrap_admin_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<bool, String> {
        let clean_email = normalize_email(email)?;
        validate_password(password)?;
        let clean_tenant = normalize_tenant_id(tenant_id)?;
        let password_hash = hash_password(password).map_err(|e| format!("hash password: {e}"))?;
        let user_id = format!("usr-{}", random_hex_suffix());
        let display = if display_name.trim().is_empty() {
            clean_email.clone()
        } else {
            display_name.trim().to_string()
        };
        let role_str = role.as_str().to_string();
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .bootstrap_admin_if_empty(
                    &user_id,
                    &clean_email,
                    &password_hash,
                    &display,
                    &clean_tenant,
                    &role_str,
                )
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn authenticate_user(
        &self,
        email: &str,
        password: &str,
        preferred_tenant: Option<&str>,
    ) -> Result<(UserRecord, String, TenantRole), String> {
        let clean_email = email.trim().to_ascii_lowercase();
        if clean_email.is_empty() || password.is_empty() {
            return Err("invalid email or password".into());
        }
        let store = self.store.clone();
        let email_lookup = clean_email.clone();
        let user_opt = block_on_cloud_io(async move {
            store
                .get_user_by_email(&email_lookup)
                .await
                .map_err(|e| e.to_string())
        })?;
        let user = user_opt
            .filter(|u| u.is_active)
            .ok_or_else(|| "invalid email or password".to_string())?;

        if !verify_password(password, &user.password_hash) {
            return Err("invalid email or password".to_string());
        }

        let user_id = user.id.clone();
        let preferred = preferred_tenant.map(|t| t.trim().to_ascii_lowercase());
        let store = self.store.clone();
        let membership: Option<(String, String)> = block_on_cloud_io(async move {
            if let Some(tid) = preferred {
                let role = store
                    .get_membership_role(&tid, &user_id)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(role.map(|r| (tid, r)))
            } else {
                let rows = store
                    .list_memberships_for_user(&user_id)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(rows.into_iter().next().map(|m| (m.tenant_id, m.role)))
            }
        })?;

        let (tenant_id, role_str) =
            membership.ok_or_else(|| "user does not belong to requested tenant".to_string())?;
        let role = TenantRole::parse(&role_str).unwrap_or(TenantRole::Member);
        Ok((map_user(user), tenant_id, role))
    }

    fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .list_users()
                .await
                .map(|rows| rows.into_iter().map(map_user).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn list_users_for_tenant(&self, tenant_id: &str) -> Result<Vec<UserRecord>, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        block_on_cloud_io(async move {
            store
                .list_users_for_tenant(&tenant)
                .await
                .map(|rows| rows.into_iter().map(map_user).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: TenantRole,
    ) -> Result<TenantMembershipRecord, String> {
        let clean_tenant = normalize_tenant_id(tenant_id)?;
        let clean_user = user_id.trim().to_string();
        let role_str = role.as_str().to_string();
        let store = self.store.clone();
        block_on_cloud_io(async move {
            store
                .upsert_membership(&clean_tenant, &clean_user, &role_str)
                .await
                .map(map_membership)
                .map_err(|e| e.to_string())
        })
    }

    fn get_membership_role(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<TenantRole>, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        let user = user_id.to_string();
        block_on_cloud_io(async move {
            store
                .get_membership_role(&tenant, &user)
                .await
                .map(|opt| opt.map(|s| TenantRole::parse(&s).unwrap_or(TenantRole::Viewer)))
                .map_err(|e| e.to_string())
        })
    }

    fn user_has_superadmin_role(&self, user_id: &str) -> Result<bool, String> {
        let store = self.store.clone();
        let user = user_id.to_string();
        block_on_cloud_io(async move {
            store
                .user_has_superadmin_role(&user)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn list_memberships(&self, tenant_id: &str) -> Result<Vec<TenantMembershipRecord>, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        block_on_cloud_io(async move {
            store
                .list_memberships(&tenant)
                .await
                .map(|rows| rows.into_iter().map(map_membership).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn mint_tenant_api_key(
        &self,
        tenant_id: &str,
        user_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String> {
        let clean_tenant = normalize_tenant_id(tenant_id)?;
        let minted = mint_api_key();
        let id = format!("key-{}", random_hex_suffix());
        let user = user_id.to_string();
        let label = label.to_string();
        let prefix = minted.key_prefix.clone();
        let hash = minted.key_hash.clone();
        let role_str = role.as_str().to_string();
        let store = self.store.clone();
        let row = block_on_cloud_io(async move {
            store
                .mint_api_key(PgNewApiKey {
                    id: &id,
                    tenant_id: &clean_tenant,
                    user_id: &user,
                    label: &label,
                    key_prefix: &prefix,
                    key_hash: &hash,
                    role: &role_str,
                    scopes: &[],
                    expires_at_ms: None,
                })
                .await
                .map_err(|e| e.to_string())
        })?;
        Ok((map_api_key_summary(row), minted))
    }

    fn mint_device_token(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String> {
        let clean_tenant = normalize_tenant_id(tenant_id)?;
        let clean_device_id = validate_device_id(device_id)?;
        let clean_label = if label.trim().is_empty() {
            clean_device_id.clone()
        } else {
            label.trim().to_string()
        };
        let minted = mint_device_token();
        let id = format!("devk-{}", random_hex_suffix());
        let user = user_id.to_string();
        let prefix = minted.key_prefix.clone();
        let hash = minted.key_hash.clone();
        let role_str = role.as_str().to_string();
        let store = self.store.clone();
        let row = block_on_cloud_io(async move {
            store
                .mint_device_token(PgNewDeviceToken {
                    id: &id,
                    tenant_id: &clean_tenant,
                    user_id: &user,
                    device_id: &clean_device_id,
                    label: &clean_label,
                    key_prefix: &prefix,
                    key_hash: &hash,
                    role: &role_str,
                    expires_at_ms: None,
                })
                .await
                .map_err(|e| e.to_string())
        })?;
        Ok((map_api_key_summary(row), minted))
    }

    fn verify_api_key(&self, raw_key: &str) -> Option<VerifiedApiKey> {
        if !raw_key.starts_with(API_KEY_PREFIX) {
            return None;
        }
        let hash = sha256_hex(raw_key.as_bytes());
        let store = self.store.clone();
        let row = block_on_cloud_io(async move {
            store
                .verify_key_by_hash(&hash, TOKEN_KIND_API_KEY)
                .await
                .ok()
                .flatten()
        })?;
        Some(map_verified_key(row))
    }

    fn verify_device_token(&self, raw_token: &str) -> Option<VerifiedApiKey> {
        if !raw_token.starts_with(DEVICE_TOKEN_PREFIX) {
            return None;
        }
        let hash = sha256_hex(raw_token.as_bytes());
        let store = self.store.clone();
        let row = block_on_cloud_io(async move {
            store
                .verify_key_by_hash(&hash, TOKEN_KIND_DEVICE)
                .await
                .ok()
                .flatten()
        })?;
        Some(map_verified_key(row))
    }

    fn revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        let key = key_id.to_string();
        let caller = caller_user_id.map(str::to_string);
        block_on_cloud_io(async move {
            store
                .revoke_key_by_kind(&tenant, &key, caller.as_deref(), TOKEN_KIND_API_KEY)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn revoke_device_token(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        let key = key_id.to_string();
        let caller = caller_user_id.map(str::to_string);
        block_on_cloud_io(async move {
            store
                .revoke_key_by_kind(&tenant, &key, caller.as_deref(), TOKEN_KIND_DEVICE)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn revoke_device_tokens(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
    ) -> Result<usize, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        let user = user_id.to_string();
        let device = device_id.to_string();
        block_on_cloud_io(async move {
            store
                .revoke_device_tokens(&tenant, &user, &device)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn list_api_keys(&self, tenant_id: &str) -> Result<Vec<ApiKeySummary>, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        block_on_cloud_io(async move {
            store
                .list_keys_by_kind(&tenant, None, TOKEN_KIND_API_KEY)
                .await
                .map(|rows| rows.into_iter().map(map_api_key_summary).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn list_device_tokens_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<ApiKeySummary>, String> {
        let store = self.store.clone();
        let tenant = tenant_id.to_string();
        let user = user_id.to_string();
        block_on_cloud_io(async move {
            store
                .list_keys_by_kind(&tenant, Some(&user), TOKEN_KIND_DEVICE)
                .await
                .map(|rows| rows.into_iter().map(map_api_key_summary).collect())
                .map_err(|e| e.to_string())
        })
    }

    fn notification_preferences(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<agistack_vault_auth::notification_preferences::NotificationPreference>, String>
    {
        let store = self.store.clone();
        let profile = profile.to_string();
        let tenant = tenant_id.to_string();
        let user = user_id.to_string();
        block_on_cloud_io(async move {
            store
                .notification_preferences(&profile, &tenant, &user)
                .await
                .map(|rows| {
                    rows.into_iter()
                        .map(|(plugin_id, enabled, revision)| {
                            agistack_vault_auth::notification_preferences::NotificationPreference {
                                plugin_id,
                                enabled,
                                revision,
                            }
                        })
                        .collect()
                })
                .map_err(|e| e.to_string())
        })
    }

    fn set_notification_preference(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
        plugin_id: &str,
        enabled: bool,
        expected_revision: u32,
    ) -> Result<bool, String> {
        let store = self.store.clone();
        let profile = profile.to_string();
        let tenant = tenant_id.to_string();
        let user = user_id.to_string();
        let plugin = plugin_id.to_string();
        block_on_cloud_io(async move {
            store
                .set_notification_preference(
                    &profile,
                    &tenant,
                    &user,
                    &plugin,
                    enabled,
                    expected_revision,
                )
                .await
                .map_err(|e| e.to_string())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_adapter_validation_matches_tenant_user_store() {
        assert_eq!(normalize_tenant_id("  AcMe  ").unwrap(), "acme");
        assert!(normalize_tenant_id("   ").is_err());
        assert!(normalize_tenant_id(&"a".repeat(65)).is_err());

        assert_eq!(
            normalize_email("  Alice@Acme.IO ").unwrap(),
            "alice@acme.io"
        );
        assert!(normalize_email("not-an-email").is_err());
        assert!(normalize_email("  ").is_err());

        assert!(validate_password("abcd").is_ok());
        assert!(validate_password("  abc  ").is_err());

        assert_eq!(
            validate_device_id("  macbook-pro:01_a.b ").unwrap(),
            "macbook-pro:01_a.b"
        );
        assert!(validate_device_id("").is_err());
        assert!(validate_device_id("bad/device").is_err());
        assert!(validate_device_id(&"d".repeat(129)).is_err());
    }
}
