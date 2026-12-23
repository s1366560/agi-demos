//! Thread-safe in-memory [`PlatformAuthStore`] for isolated unit, E2E, and synthetic tests.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminApiKeyStatus, AdminMembershipDto, AdminSessionSummaryDto, AdminTenantDto,
    AdminTenantStatus, AdminUserDto, ClusterIsolationMode, PlatformRoleDto,
    TenantClusterBindingDto,
};
use agistack_vault_auth::verify_password;
use async_trait::async_trait;
use uuid::Uuid;

use crate::auth_store::{PlatformAuthStore, PlatformRoleBinding, VerifiedIdentity};
use crate::error::{now_ms, GovernanceError, GovernanceResult};

#[derive(Clone)]
pub(crate) struct MemTenant {
    id: String,
    name: String,
    tier: String,
    status: AdminTenantStatus,
    created_at_ms: i64,
    updated_at_ms: i64,
    suspended_at_ms: Option<i64>,
}

#[derive(Clone)]
pub(crate) struct MemUser {
    pub(crate) id: String,
    pub(crate) email: String,
    pub(crate) display_name: String,
    pub(crate) password_hash: String,
    pub(crate) is_active: bool,
    pub(crate) created_at_ms: i64,
}

#[derive(Clone)]
pub(crate) enum MemPlatformRoleState {
    Active(PlatformRoleBinding),
    Revoked,
}

#[derive(Default)]
pub(crate) struct MemAuthState {
    pub(crate) tenants: BTreeMap<String, MemTenant>,
    pub(crate) users: BTreeMap<String, MemUser>,
    pub(crate) memberships: BTreeMap<(String, String), (String, i64)>,
    pub(crate) api_keys: BTreeMap<String, AdminApiKeyDto>,
    pub(crate) sessions: BTreeMap<String, AdminSessionSummaryDto>,
    pub(crate) platform_roles: BTreeMap<String, MemPlatformRoleState>,
    pub(crate) cluster_bindings: BTreeMap<String, TenantClusterBindingDto>,
}

/// Thread-safe in-memory [`PlatformAuthStore`] for isolated unit, E2E, and synthetic tests.
#[derive(Clone, Default)]
pub struct InMemoryPlatformAuthStore {
    pub(crate) state: Arc<RwLock<MemAuthState>>,
}

impl InMemoryPlatformAuthStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seed_api_key(&self, key: AdminApiKeyDto) {
        if let Ok(mut g) = self.state.write() {
            g.api_keys.insert(key.id.clone(), key);
        }
    }

    fn build_tenant_dto(g: &MemAuthState, t: &MemTenant) -> AdminTenantDto {
        let now = now_ms();
        let member_count = g.memberships.keys().filter(|(tid, _)| tid == &t.id).count() as u64;
        let active_api_key_count = g
            .api_keys
            .values()
            .filter(|k| {
                k.tenant_id == t.id
                    && AdminApiKeyStatus::derive(k.expires_at_ms, k.revoked_at_ms, now).is_active()
            })
            .count() as u64;
        AdminTenantDto {
            id: t.id.clone(),
            name: t.name.clone(),
            status: t.status,
            tier: t.tier.clone(),
            created_at_ms: t.created_at_ms,
            updated_at_ms: t.updated_at_ms,
            suspended_at_ms: t.suspended_at_ms,
            member_count,
            active_api_key_count,
            session_count: 0,
            cluster_binding: g.cluster_bindings.get(&t.id).cloned(),
        }
    }

    pub(crate) fn build_user_dto(g: &MemAuthState, u: &MemUser) -> AdminUserDto {
        let memberships: Vec<AdminMembershipDto> = g
            .memberships
            .iter()
            .filter(|((_, uid), _)| uid == &u.id)
            .map(|((tid, uid), (role, created_at_ms))| AdminMembershipDto {
                tenant_id: tid.clone(),
                user_id: uid.clone(),
                email: u.email.clone(),
                display_name: u.display_name.clone(),
                role: role.clone(),
                created_at_ms: *created_at_ms,
            })
            .collect();
        let platform_role = match g.platform_roles.get(&u.id) {
            Some(MemPlatformRoleState::Active(b)) => Some(b.role),
            Some(MemPlatformRoleState::Revoked) => None,
            None => memberships
                .iter()
                .any(|m| m.role == "superadmin")
                .then_some(PlatformRoleDto::PlatformSuperadmin),
        };
        AdminUserDto {
            id: u.id.clone(),
            email: u.email.clone(),
            display_name: u.display_name.clone(),
            is_active: u.is_active,
            created_at_ms: u.created_at_ms,
            platform_role,
            memberships,
        }
    }

    fn effective_platform_role(
        g: &MemAuthState,
        user_id: &str,
        tenant_role: &str,
    ) -> Option<PlatformRoleDto> {
        match g.platform_roles.get(user_id) {
            Some(MemPlatformRoleState::Active(binding)) => Some(binding.role),
            Some(MemPlatformRoleState::Revoked) => None,
            None if tenant_role == "superadmin" => Some(PlatformRoleDto::PlatformSuperadmin),
            None => None,
        }
    }
}

#[async_trait]
impl PlatformAuthStore for InMemoryPlatformAuthStore {
    async fn authenticate(
        &self,
        email: &str,
        password: &str,
        requested_tenant_id: Option<&str>,
    ) -> GovernanceResult<VerifiedIdentity> {
        let email_norm = email.trim().to_ascii_lowercase();
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let user = guard
            .users
            .values()
            .find(|u| u.email == email_norm)
            .ok_or_else(|| GovernanceError::Forbidden("invalid credentials".into()))?;
        if !user.is_active {
            return Err(GovernanceError::Forbidden(
                "user account is inactive".into(),
            ));
        }
        if !verify_password(password, &user.password_hash) {
            return Err(GovernanceError::Forbidden("invalid credentials".into()));
        }
        let (tenant_id, role) = if let Some(req_tid) = requested_tenant_id {
            let (role, _) = guard
                .memberships
                .get(&(req_tid.to_string(), user.id.clone()))
                .ok_or_else(|| {
                    GovernanceError::Forbidden(format!(
                        "user is not a member of tenant '{req_tid}'"
                    ))
                })?;
            (req_tid.to_string(), role.clone())
        } else {
            guard
                .memberships
                .iter()
                .find(|((_, uid), _)| uid == &user.id)
                .map(|((tid, _), (role, _))| (tid.clone(), role.clone()))
                .ok_or_else(|| GovernanceError::Forbidden("user has no tenant membership".into()))?
        };
        let tenant = guard
            .tenants
            .get(&tenant_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("tenant '{tenant_id}'")))?;
        let platform_role = Self::effective_platform_role(&guard, &user.id, &role);
        if tenant.status != AdminTenantStatus::Active && platform_role.is_none() {
            return Err(GovernanceError::Forbidden(format!(
                "tenant '{tenant_id}' is {}",
                tenant.status.as_str()
            )));
        }
        Ok(VerifiedIdentity {
            user_id: user.id.clone(),
            email: user.email.clone(),
            display_name: user.display_name.clone(),
            is_active: user.is_active,
            tenant_id,
            tenant_status: tenant.status,
            tenant_role: role,
            platform_role,
        })
    }

    async fn resolve_active_identity(
        &self,
        user_id: &str,
        tenant_id: &str,
        session_id: &str,
    ) -> GovernanceResult<Option<VerifiedIdentity>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        let Some(sess) = guard.sessions.get(session_id) else {
            return Ok(None);
        };
        if !sess.active || sess.revoked_at_ms.is_some() || sess.expires_at_ms <= now {
            return Ok(None);
        }
        if sess.user_id != user_id || sess.tenant_id != tenant_id {
            return Ok(None);
        }
        let Some(user) = guard.users.get(user_id) else {
            return Ok(None);
        };
        if !user.is_active {
            return Ok(None);
        }
        let Some((role, _)) = guard
            .memberships
            .get(&(tenant_id.to_string(), user_id.to_string()))
        else {
            return Ok(None);
        };
        let Some(tenant) = guard.tenants.get(tenant_id) else {
            return Ok(None);
        };
        let platform_role = Self::effective_platform_role(&guard, user_id, role);
        if tenant.status != AdminTenantStatus::Active && platform_role.is_none() {
            return Ok(None);
        }
        Ok(Some(VerifiedIdentity {
            user_id: user.id.clone(),
            email: user.email.clone(),
            display_name: user.display_name.clone(),
            is_active: user.is_active,
            tenant_id: tenant_id.to_string(),
            tenant_status: tenant.status,
            tenant_role: role.clone(),
            platform_role,
        }))
    }

    async fn create_session(
        &self,
        user_id: &str,
        tenant_id: &str,
        _token_hash: &str,
        expires_at_ms: i64,
    ) -> GovernanceResult<AdminSessionSummaryDto> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if !guard.tenants.contains_key(tenant_id) {
            return Err(GovernanceError::NotFound(format!("tenant '{tenant_id}'")));
        }
        if !guard.users.contains_key(user_id) {
            return Err(GovernanceError::NotFound(format!("user '{user_id}'")));
        }
        let now = now_ms();
        let dto = AdminSessionSummaryDto {
            session_id: format!("asess_{}", Uuid::new_v4().simple()),
            user_id: user_id.to_string(),
            tenant_id: tenant_id.to_string(),
            created_at_ms: now,
            expires_at_ms,
            revoked_at_ms: None,
            active: expires_at_ms > now,
        };
        guard.sessions.insert(dto.session_id.clone(), dto.clone());
        Ok(dto)
    }

    async fn is_session_active(&self, session_id: &str) -> GovernanceResult<bool> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        Ok(guard
            .sessions
            .get(session_id)
            .is_some_and(|s| s.active && s.revoked_at_ms.is_none() && s.expires_at_ms > now))
    }

    async fn revoke_session(&self, session_id: &str) -> GovernanceResult<bool> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if let Some(s) = guard.sessions.get_mut(session_id) {
            if s.revoked_at_ms.is_none() {
                s.revoked_at_ms = Some(now_ms());
                s.active = false;
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn revoke_all_user_sessions(&self, user_id: &str) -> GovernanceResult<u64> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        let mut count = 0u64;
        for s in guard.sessions.values_mut() {
            if s.user_id == user_id && s.revoked_at_ms.is_none() {
                s.revoked_at_ms = Some(now);
                s.active = false;
                count += 1;
            }
        }
        Ok(count)
    }

    async fn list_user_sessions(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Vec<AdminSessionSummaryDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        let mut out: Vec<AdminSessionSummaryDto> = guard
            .sessions
            .values()
            .filter(|s| s.user_id == user_id)
            .cloned()
            .map(|mut s| {
                s.active = s.revoked_at_ms.is_none() && s.expires_at_ms > now;
                s
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(out)
    }

    async fn list_tenants(&self) -> GovernanceResult<Vec<AdminTenantDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(guard
            .tenants
            .values()
            .map(|t| Self::build_tenant_dto(&guard, t))
            .collect())
    }

    async fn get_tenant(&self, tenant_id: &str) -> GovernanceResult<Option<AdminTenantDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(guard
            .tenants
            .get(tenant_id)
            .map(|t| Self::build_tenant_dto(&guard, t)))
    }

    async fn create_tenant(
        &self,
        id: &str,
        name: &str,
        tier: &str,
    ) -> GovernanceResult<AdminTenantDto> {
        let id = id.trim();
        let name = name.trim();
        if id.is_empty() || name.is_empty() {
            return Err(GovernanceError::Validation(
                "tenant id and name must be non-empty".into(),
            ));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if guard.tenants.contains_key(id) {
            return Err(GovernanceError::Conflict(format!(
                "tenant '{id}' already exists"
            )));
        }
        let now = now_ms();
        let t = MemTenant {
            id: id.to_string(),
            name: name.to_string(),
            tier: if tier.trim().is_empty() {
                "standard".to_string()
            } else {
                tier.trim().to_string()
            },
            status: AdminTenantStatus::Active,
            created_at_ms: now,
            updated_at_ms: now,
            suspended_at_ms: None,
        };
        guard.tenants.insert(id.to_string(), t.clone());
        Ok(Self::build_tenant_dto(&guard, &t))
    }

    async fn update_tenant(
        &self,
        tenant_id: &str,
        name: Option<&str>,
        tier: Option<&str>,
        status: Option<AdminTenantStatus>,
    ) -> GovernanceResult<AdminTenantDto> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        let now = now_ms();
        let updated = {
            let t = guard
                .tenants
                .get_mut(tenant_id)
                .ok_or_else(|| GovernanceError::NotFound(format!("tenant '{tenant_id}'")))?;
            if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
                t.name = n.to_string();
            }
            if let Some(tr) = tier.map(str::trim).filter(|s| !s.is_empty()) {
                t.tier = tr.to_string();
            }
            if let Some(st) = status {
                t.status = st;
                t.suspended_at_ms = match st {
                    AdminTenantStatus::Active => None,
                    AdminTenantStatus::Suspended | AdminTenantStatus::Deprovisioning => Some(now),
                };
            }
            t.updated_at_ms = now;
            t.clone()
        };
        Ok(Self::build_tenant_dto(&guard, &updated))
    }

    async fn get_cluster_binding(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Option<TenantClusterBindingDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(guard.cluster_bindings.get(tenant_id).cloned())
    }

    async fn list_cluster_bindings(&self) -> GovernanceResult<Vec<TenantClusterBindingDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(guard.cluster_bindings.values().cloned().collect())
    }

    async fn upsert_cluster_binding(
        &self,
        tenant_id: &str,
        cluster_namespace: &str,
        cluster_name: &str,
        isolation_mode: ClusterIsolationMode,
    ) -> GovernanceResult<TenantClusterBindingDto> {
        if cluster_namespace.trim().is_empty() || cluster_name.trim().is_empty() {
            return Err(GovernanceError::Validation(
                "cluster_namespace and cluster_name must be non-empty".into(),
            ));
        }
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if !guard.tenants.contains_key(tenant_id) {
            return Err(GovernanceError::NotFound(format!("tenant '{tenant_id}'")));
        }
        let dto = TenantClusterBindingDto {
            tenant_id: tenant_id.to_string(),
            cluster_namespace: cluster_namespace.trim().to_string(),
            cluster_name: cluster_name.trim().to_string(),
            isolation_mode,
            status: "active".to_string(),
            bound_at_ms: now_ms(),
        };
        guard
            .cluster_bindings
            .insert(tenant_id.to_string(), dto.clone());
        Ok(dto)
    }

    async fn list_users(&self, tenant_filter: Option<&str>) -> GovernanceResult<Vec<AdminUserDto>> {
        self.mem_list_users(tenant_filter)
    }

    async fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminUserDto> {
        self.mem_create_user(email, display_name, password, tenant_id, role)
    }

    async fn update_user(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        is_active: Option<bool>,
    ) -> GovernanceResult<AdminUserDto> {
        self.mem_update_user(user_id, display_name, is_active)
    }

    async fn list_memberships(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminMembershipDto>> {
        self.mem_list_memberships(tenant_id)
    }

    async fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminMembershipDto> {
        self.mem_assign_membership(tenant_id, user_id, role)
    }

    async fn remove_membership(&self, tenant_id: &str, user_id: &str) -> GovernanceResult<bool> {
        self.mem_remove_membership(tenant_id, user_id)
    }

    async fn list_api_keys(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminApiKeyDto>> {
        self.mem_list_api_keys(tenant_id)
    }

    async fn revoke_api_key(&self, tenant_id: &str, key_id: &str) -> GovernanceResult<bool> {
        self.mem_revoke_api_key(tenant_id, key_id)
    }

    async fn get_platform_role(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Option<PlatformRoleBinding>> {
        self.mem_get_platform_role(user_id)
    }

    async fn set_platform_role(
        &self,
        user_id: &str,
        role: PlatformRoleDto,
        allowed_namespaces: Vec<String>,
        granted_by: &str,
    ) -> GovernanceResult<PlatformRoleBinding> {
        self.mem_set_platform_role(user_id, role, allowed_namespaces, granted_by)
    }

    async fn revoke_platform_role(&self, user_id: &str) -> GovernanceResult<bool> {
        self.mem_revoke_platform_role(user_id)
    }
}
