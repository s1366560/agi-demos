//! Thread-safe in-memory [`PlatformAuthStore`] for isolated unit, E2E, and synthetic tests.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminMembershipDto, AdminSessionSummaryDto, AdminTenantDto, AdminTenantStatus,
    AdminUserDto, ClusterIsolationMode, PlatformRoleDto, TenantClusterBindingDto,
};
use agistack_vault_auth::{hash_password, verify_password, TenantRole};
use async_trait::async_trait;
use uuid::Uuid;

use crate::auth_store::{PlatformAuthStore, PlatformRoleBinding, VerifiedIdentity};
use crate::error::{now_ms, GovernanceError, GovernanceResult};

#[derive(Clone)]
struct MemTenant {
    id: String,
    name: String,
    tier: String,
    status: AdminTenantStatus,
    created_at_ms: i64,
    updated_at_ms: i64,
    suspended_at_ms: Option<i64>,
}

#[derive(Clone)]
struct MemUser {
    id: String,
    email: String,
    display_name: String,
    password_hash: String,
    is_active: bool,
    created_at_ms: i64,
}

#[derive(Clone)]
enum MemPlatformRoleState {
    Active(PlatformRoleBinding),
    Revoked,
}

#[derive(Default)]
struct MemAuthState {
    tenants: BTreeMap<String, MemTenant>,
    users: BTreeMap<String, MemUser>,
    memberships: BTreeMap<(String, String), (String, i64)>,
    api_keys: BTreeMap<String, AdminApiKeyDto>,
    sessions: BTreeMap<String, AdminSessionSummaryDto>,
    platform_roles: BTreeMap<String, MemPlatformRoleState>,
    cluster_bindings: BTreeMap<String, TenantClusterBindingDto>,
}

/// Thread-safe in-memory [`PlatformAuthStore`] for isolated unit, E2E, and synthetic tests.
#[derive(Clone, Default)]
pub struct InMemoryPlatformAuthStore {
    state: Arc<RwLock<MemAuthState>>,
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
        let member_count = g.memberships.keys().filter(|(tid, _)| tid == &t.id).count() as u64;
        let active_api_key_count = g
            .api_keys
            .values()
            .filter(|k| k.tenant_id == t.id && k.revoked_at_ms.is_none())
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

    fn build_user_dto(g: &MemAuthState, u: &MemUser) -> AdminUserDto {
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
        let dto = AdminSessionSummaryDto {
            session_id: format!("asess_{}", Uuid::new_v4().simple()),
            user_id: user_id.to_string(),
            tenant_id: tenant_id.to_string(),
            created_at_ms: now_ms(),
            expires_at_ms,
            revoked_at_ms: None,
            active: true,
        };
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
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

    async fn create_user(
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

    async fn update_user(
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

    async fn list_memberships(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminMembershipDto>> {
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

    async fn assign_membership(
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

    async fn remove_membership(&self, tenant_id: &str, user_id: &str) -> GovernanceResult<bool> {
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

    async fn list_api_keys(&self, tenant_id: &str) -> GovernanceResult<Vec<AdminApiKeyDto>> {
        let guard = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        Ok(guard
            .api_keys
            .values()
            .filter(|k| k.tenant_id == tenant_id)
            .cloned()
            .collect())
    }

    async fn revoke_api_key(&self, tenant_id: &str, key_id: &str) -> GovernanceResult<bool> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("auth store lock poisoned".into()))?;
        if let Some(k) = guard.api_keys.get_mut(key_id) {
            if k.tenant_id == tenant_id && k.revoked_at_ms.is_none() {
                k.revoked_at_ms = Some(now_ms());
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn get_platform_role(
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

    async fn set_platform_role(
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

    async fn revoke_platform_role(&self, user_id: &str) -> GovernanceResult<bool> {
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
