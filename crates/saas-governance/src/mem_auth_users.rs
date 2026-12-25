//! In-memory user, membership, API key, and platform role helpers for [`InMemoryPlatformAuthStore`].

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminApiKeyStatus, AdminMembershipDto, AdminUserDto, PlatformRoleDto,
};
use agistack_vault_auth::{hash_password, TenantRole};
use uuid::Uuid;

use crate::auth_store::PlatformRoleBinding;
use crate::error::{now_ms, GovernanceError, GovernanceResult};
use crate::mem_auth::{InMemoryPlatformAuthStore, MemPlatformRoleState, MemUser};

impl InMemoryPlatformAuthStore {
    pub(crate) fn mem_list_users(
        &self,
        tenant_filter: Option<&str>,
    ) -> GovernanceResult<Vec<AdminUserDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let mut out = Vec::new();
        for user in guard.users.values() {
            if let Some(tid) = tenant_filter {
                if !guard
                    .memberships
                    .contains_key(&(tid.to_string(), user.id.clone()))
                {
                    continue;
                }
            }
            out.push(Self::build_user_dto(&guard, user));
        }
        Ok(out)
    }

    pub(crate) fn mem_create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminUserDto> {
        let email_norm = email.trim().to_ascii_lowercase();
        if !email_norm.contains('@') || password.trim().len() < 8 {
            return Err(GovernanceError::Validation(
                "valid email and password (>= 8 non-whitespace chars) are required".into(),
            ));
        }
        let parsed_role = TenantRole::parse(role)
            .ok_or_else(|| GovernanceError::Validation(format!("invalid role '{role}'")))?;
        let hash = hash_password(password)
            .map_err(|e| GovernanceError::Storage(format!("hash password: {e}")))?;

        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if !guard.tenants.contains_key(tenant_id) {
            return Err(GovernanceError::NotFound(format!("tenant '{tenant_id}'")));
        }
        if guard.users.values().any(|u| u.email == email_norm) {
            return Err(GovernanceError::Conflict(format!(
                "user with email '{email_norm}' already exists"
            )));
        }
        let now = now_ms();
        let uid = format!("usr_{}", Uuid::new_v4().simple());
        let u = MemUser {
            id: uid.clone(),
            email: email_norm,
            display_name: display_name.trim().to_string(),
            password_hash: hash,
            is_active: true,
            created_at_ms: now,
        };
        guard.users.insert(uid.clone(), u.clone());
        guard.memberships.insert(
            (tenant_id.to_string(), uid),
            (parsed_role.as_str().to_string(), now),
        );
        Ok(Self::build_user_dto(&guard, &u))
    }

    pub(crate) fn mem_update_user(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        is_active: Option<bool>,
    ) -> GovernanceResult<AdminUserDto> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let mut deactivated = false;
        let updated = {
            let u = guard
                .users
                .get_mut(user_id)
                .ok_or_else(|| GovernanceError::NotFound(format!("user '{user_id}'")))?;
            if let Some(dn) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
                u.display_name = dn.to_string();
            }
            if let Some(active) = is_active {
                if u.is_active && !active {
                    deactivated = true;
                }
                u.is_active = active;
            }
            u.clone()
        };
        if deactivated {
            let now = now_ms();
            for s in guard.sessions.values_mut() {
                if s.user_id == user_id && s.revoked_at_ms.is_none() {
                    s.revoked_at_ms = Some(now);
                    s.active = false;
                }
            }
        }
        Ok(Self::build_user_dto(&guard, &updated))
    }

    pub(crate) fn mem_list_memberships(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Vec<AdminMembershipDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let mut out = Vec::new();
        for ((tid, uid), (role, created_at_ms)) in &guard.memberships {
            if tid != tenant_id {
                continue;
            }
            if let Some(u) = guard.users.get(uid) {
                out.push(AdminMembershipDto {
                    tenant_id: tid.clone(),
                    user_id: uid.clone(),
                    email: u.email.clone(),
                    display_name: u.display_name.clone(),
                    role: role.clone(),
                    created_at_ms: *created_at_ms,
                });
            }
        }
        Ok(out)
    }

    pub(crate) fn mem_assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminMembershipDto> {
        let parsed = TenantRole::parse(role)
            .ok_or_else(|| GovernanceError::Validation(format!("invalid role '{role}'")))?;
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if !guard.tenants.contains_key(tenant_id) {
            return Err(GovernanceError::NotFound(format!("tenant '{tenant_id}'")));
        }
        let user = guard
            .users
            .get(user_id)
            .cloned()
            .ok_or_else(|| GovernanceError::NotFound(format!("user '{user_id}'")))?;
        let now = now_ms();
        guard.memberships.insert(
            (tenant_id.to_string(), user_id.to_string()),
            (parsed.as_str().to_string(), now),
        );
        Ok(AdminMembershipDto {
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            email: user.email,
            display_name: user.display_name,
            role: parsed.as_str().to_string(),
            created_at_ms: now,
        })
    }

    pub(crate) fn mem_remove_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> GovernanceResult<bool> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let removed = guard
            .memberships
            .remove(&(tenant_id.to_string(), user_id.to_string()))
            .is_some();
        if removed {
            let now = now_ms();
            for s in guard.sessions.values_mut() {
                if s.user_id == user_id && s.tenant_id == tenant_id && s.revoked_at_ms.is_none() {
                    s.revoked_at_ms = Some(now);
                    s.active = false;
                }
            }
        }
        Ok(removed)
    }

    pub(crate) fn mem_list_api_keys(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Vec<AdminApiKeyDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        let mut out: Vec<AdminApiKeyDto> = guard
            .api_keys
            .values()
            .filter(|k| k.tenant_id == tenant_id)
            .cloned()
            .map(|mut k| {
                let status = AdminApiKeyStatus::derive(k.expires_at_ms, k.revoked_at_ms, now);
                k.status = status;
                k.active = status.is_active();
                k
            })
            .collect();
        out.sort_by_key(|k| std::cmp::Reverse(k.created_at_ms));
        Ok(out)
    }

    pub(crate) fn mem_revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> GovernanceResult<bool> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if let Some(k) = guard.api_keys.get_mut(key_id) {
            if k.tenant_id == tenant_id && k.revoked_at_ms.is_none() {
                k.revoked_at_ms = Some(now_ms());
                k.status = AdminApiKeyStatus::Revoked;
                k.active = false;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn mem_get_platform_role(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Option<PlatformRoleBinding>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(match guard.platform_roles.get(user_id) {
            Some(MemPlatformRoleState::Active(b)) => Some(b.clone()),
            _ => None,
        })
    }

    pub(crate) fn mem_set_platform_role(
        &self,
        user_id: &str,
        role: PlatformRoleDto,
        allowed_namespaces: Vec<String>,
        granted_by: &str,
    ) -> GovernanceResult<PlatformRoleBinding> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if !guard.users.contains_key(user_id) {
            return Err(GovernanceError::NotFound(format!("user '{user_id}'")));
        }
        let binding = PlatformRoleBinding {
            user_id: user_id.to_string(),
            role,
            allowed_namespaces,
            granted_by: granted_by.to_string(),
            granted_at_ms: now_ms(),
        };
        guard.platform_roles.insert(
            user_id.to_string(),
            MemPlatformRoleState::Active(binding.clone()),
        );
        Ok(binding)
    }

    pub(crate) fn mem_revoke_platform_role(&self, user_id: &str) -> GovernanceResult<bool> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        match guard.platform_roles.get(user_id) {
            Some(MemPlatformRoleState::Active(_)) => {
                guard
                    .platform_roles
                    .insert(user_id.to_string(), MemPlatformRoleState::Revoked);
                Ok(true)
            }
            Some(MemPlatformRoleState::Revoked) => Ok(false),
            None => {
                let is_legacy_super = guard
                    .memberships
                    .iter()
                    .any(|((_, uid), (role, _))| uid == user_id && role == "superadmin");
                if is_legacy_super {
                    guard
                        .platform_roles
                        .insert(user_id.to_string(), MemPlatformRoleState::Revoked);
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }
}
