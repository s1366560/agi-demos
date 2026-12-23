//! PostgreSQL user, membership, API key, and platform role helpers for [`PgPlatformAuthStore`].

use std::collections::BTreeMap;

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminApiKeyStatus, AdminMembershipDto, AdminUserDto, PlatformRoleDto,
};
use agistack_vault_auth::{hash_password, TenantRole};
use sqlx::Row;
use uuid::Uuid;

use crate::auth_store::{PlatformAuthStore, PlatformRoleBinding};
use crate::error::{now_ms, GovernanceError, GovernanceResult};
use crate::pg_auth::{pg_err, PgPlatformAuthStore};

impl PgPlatformAuthStore {
    pub(crate) async fn pg_list_users(
        &self,
        tenant_filter: Option<&str>,
    ) -> GovernanceResult<Vec<AdminUserDto>> {
        let user_rows = if let Some(tid) = tenant_filter {
            sqlx::query(
                "SELECT u.id, u.email, u.display_name, u.is_active, u.created_at_ms, \
                        p.user_id AS binding_user_id, p.role AS platform_role, p.revoked_at_ms AS platform_revoked_at_ms \
                 FROM users u \
                 JOIN memberships m ON m.user_id = u.id AND m.tenant_id = $1 \
                 LEFT JOIN platform_role_bindings p ON p.user_id = u.id \
                 ORDER BY u.created_at_ms ASC",
            )
            .bind(tid)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| pg_err("list users scoped", e))?
        } else {
            sqlx::query(
                "SELECT u.id, u.email, u.display_name, u.is_active, u.created_at_ms, \
                        p.user_id AS binding_user_id, p.role AS platform_role, p.revoked_at_ms AS platform_revoked_at_ms \
                 FROM users u \
                 LEFT JOIN platform_role_bindings p ON p.user_id = u.id \
                 ORDER BY u.created_at_ms ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(|e| pg_err("list all users", e))?
        };
        let mem_rows = sqlx::query(
            "SELECT m.tenant_id, m.user_id, u.email, u.display_name, m.role, m.created_at_ms \
             FROM memberships m JOIN users u ON u.id = m.user_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list all memberships", e))?;
        let mut by_user: BTreeMap<String, Vec<AdminMembershipDto>> = BTreeMap::new();
        for mr in mem_rows {
            let uid: String = mr.get("user_id");
            by_user
                .entry(uid.clone())
                .or_default()
                .push(AdminMembershipDto {
                    tenant_id: mr.get("tenant_id"),
                    user_id: uid,
                    email: mr.get("email"),
                    display_name: mr.get("display_name"),
                    role: mr.get("role"),
                    created_at_ms: mr.get("created_at_ms"),
                });
        }
        Ok(user_rows
            .into_iter()
            .map(|r| {
                let uid: String = r.get("id");
                let binding_exists = r.get::<Option<String>, _>("binding_user_id").is_some();
                let raw_pr: Option<String> = r.get("platform_role");
                let revoked_at: Option<i64> = r.get("platform_revoked_at_ms");
                let memberships = by_user.remove(&uid).unwrap_or_default();
                let pr = if binding_exists {
                    if revoked_at.is_some() {
                        None
                    } else {
                        raw_pr.as_deref().and_then(PlatformRoleDto::parse)
                    }
                } else {
                    memberships
                        .iter()
                        .any(|m| m.role == "superadmin")
                        .then_some(PlatformRoleDto::PlatformSuperadmin)
                };
                AdminUserDto {
                    id: uid,
                    email: r.get("email"),
                    display_name: r.get("display_name"),
                    is_active: r.get("is_active"),
                    created_at_ms: r.get("created_at_ms"),
                    platform_role: pr,
                    memberships,
                }
            })
            .collect())
    }

    pub(crate) async fn pg_create_user(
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
        let parsed = TenantRole::parse(role)
            .ok_or_else(|| GovernanceError::Validation(format!("invalid role '{role}'")))?;
        let pw_hash = hash_password(password)
            .map_err(|e| GovernanceError::Storage(format!("hash password: {e}")))?;
        let uid = format!("usr_{}", Uuid::new_v4().simple());
        let now = now_ms();
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms) \
             VALUES ($1, $2, $3, $4, TRUE, $5, $5)",
        )
        .bind(&uid)
        .bind(&email_norm)
        .bind(&pw_hash)
        .bind(display_name.trim())
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| pg_err("insert user", e))?;
        sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms) VALUES ($1, $2, $3, $4)",
        )
        .bind(tenant_id)
        .bind(&uid)
        .bind(parsed.as_str())
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| pg_err("insert initial membership", e))?;
        tx.commit().await.map_err(|e| pg_err("commit user tx", e))?;
        Ok(AdminUserDto {
            id: uid.clone(),
            email: email_norm.clone(),
            display_name: display_name.trim().to_string(),
            is_active: true,
            created_at_ms: now,
            platform_role: (parsed == TenantRole::Superadmin)
                .then_some(PlatformRoleDto::PlatformSuperadmin),
            memberships: vec![AdminMembershipDto {
                tenant_id: tenant_id.to_string(),
                user_id: uid,
                email: email_norm,
                display_name: display_name.trim().to_string(),
                role: parsed.as_str().to_string(),
                created_at_ms: now,
            }],
        })
    }

    pub(crate) async fn pg_update_user(
        &self,
        user_id: &str,
        display_name: Option<&str>,
        is_active: Option<bool>,
    ) -> GovernanceResult<AdminUserDto> {
        let now = now_ms();
        if let Some(dn) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
            sqlx::query("UPDATE users SET display_name = $2, updated_at_ms = $3 WHERE id = $1")
                .bind(user_id)
                .bind(dn)
                .bind(now)
                .execute(&self.pool)
                .await
                .map_err(|e| pg_err("update user display_name", e))?;
        }
        if let Some(active) = is_active {
            sqlx::query("UPDATE users SET is_active = $2, updated_at_ms = $3 WHERE id = $1")
                .bind(user_id)
                .bind(active)
                .bind(now)
                .execute(&self.pool)
                .await
                .map_err(|e| pg_err("update user is_active", e))?;
            if !active {
                let _ = self.revoke_all_user_sessions(user_id).await?;
            }
        }
        self.pg_list_users(None)
            .await?
            .into_iter()
            .find(|u| u.id == user_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("user '{user_id}'")))
    }

    pub(crate) async fn pg_list_memberships(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Vec<AdminMembershipDto>> {
        let rows = sqlx::query(
            "SELECT m.tenant_id, m.user_id, u.email, u.display_name, m.role, m.created_at_ms \
             FROM memberships m JOIN users u ON u.id = m.user_id \
             WHERE m.tenant_id = $1 ORDER BY m.created_at_ms ASC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list memberships", e))?;
        Ok(rows
            .into_iter()
            .map(|r| AdminMembershipDto {
                tenant_id: r.get("tenant_id"),
                user_id: r.get("user_id"),
                email: r.get("email"),
                display_name: r.get("display_name"),
                role: r.get("role"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect())
    }

    pub(crate) async fn pg_assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> GovernanceResult<AdminMembershipDto> {
        let parsed = TenantRole::parse(role)
            .ok_or_else(|| GovernanceError::Validation(format!("invalid role '{role}'")))?;
        let now = now_ms();
        sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET role = EXCLUDED.role",
        )
        .bind(tenant_id)
        .bind(user_id)
        .bind(parsed.as_str())
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("assign membership", e))?;
        self.pg_list_memberships(tenant_id)
            .await?
            .into_iter()
            .find(|m| m.user_id == user_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("membership '{tenant_id}/{user_id}'")))
    }

    pub(crate) async fn pg_remove_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> GovernanceResult<bool> {
        let res = sqlx::query("DELETE FROM memberships WHERE tenant_id = $1 AND user_id = $2")
            .bind(tenant_id)
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(|e| pg_err("remove membership", e))?;
        if res.rows_affected() > 0 {
            let _ = sqlx::query(
                "UPDATE user_sessions SET revoked_at_ms = $3 \
                 WHERE user_id = $1 AND tenant_id = $2 AND revoked_at_ms IS NULL",
            )
            .bind(user_id)
            .bind(tenant_id)
            .bind(now_ms())
            .execute(&self.pool)
            .await;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) async fn pg_list_api_keys(
        &self,
        tenant_id: &str,
    ) -> GovernanceResult<Vec<AdminApiKeyDto>> {
        let now = now_ms();
        let rows = sqlx::query(
            "SELECT id, tenant_id, user_id, name, key_prefix, role, token_kind, device_id, created_at_ms, expires_at_ms, revoked_at_ms \
             FROM api_keys WHERE tenant_id = $1 ORDER BY created_at_ms DESC",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list api keys", e))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let expires_at_ms: Option<i64> = r.get("expires_at_ms");
                let revoked_at_ms: Option<i64> = r.get("revoked_at_ms");
                let status = AdminApiKeyStatus::derive(expires_at_ms, revoked_at_ms, now);
                AdminApiKeyDto {
                    id: r.get("id"),
                    tenant_id: r.get("tenant_id"),
                    user_id: r.get("user_id"),
                    name: r.get("name"),
                    key_prefix: r.get("key_prefix"),
                    role: r.get("role"),
                    token_kind: r.get("token_kind"),
                    device_id: r.get("device_id"),
                    created_at_ms: r.get("created_at_ms"),
                    last_used_at_ms: None,
                    expires_at_ms,
                    revoked_at_ms,
                    active: status.is_active(),
                    status,
                }
            })
            .collect())
    }

    pub(crate) async fn pg_revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
    ) -> GovernanceResult<bool> {
        let res = sqlx::query(
            "UPDATE api_keys SET revoked_at_ms = $3 WHERE tenant_id = $1 AND id = $2 AND revoked_at_ms IS NULL",
        )
        .bind(tenant_id)
        .bind(key_id)
        .bind(now_ms())
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("revoke api key", e))?;
        Ok(res.rows_affected() > 0)
    }

    pub(crate) async fn pg_get_platform_role(
        &self,
        user_id: &str,
    ) -> GovernanceResult<Option<PlatformRoleBinding>> {
        let row = sqlx::query(
            "SELECT user_id, role, scope_json, granted_by, granted_at_ms \
             FROM platform_role_bindings WHERE user_id = $1 AND revoked_at_ms IS NULL",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("get platform role", e))?;
        Ok(row.and_then(|r| {
            let role = PlatformRoleDto::parse(&r.get::<String, _>("role"))?;
            let scope: serde_json::Value = r.get("scope_json");
            let allowed_namespaces = scope
                .get("allowed_namespaces")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Some(PlatformRoleBinding {
                user_id: r.get("user_id"),
                role,
                allowed_namespaces,
                granted_by: r.get("granted_by"),
                granted_at_ms: r.get("granted_at_ms"),
            })
        }))
    }

    pub(crate) async fn pg_set_platform_role(
        &self,
        user_id: &str,
        role: PlatformRoleDto,
        allowed_namespaces: Vec<String>,
        granted_by: &str,
    ) -> GovernanceResult<PlatformRoleBinding> {
        let now = now_ms();
        let scope = serde_json::json!({ "allowed_namespaces": allowed_namespaces });
        sqlx::query(
            "INSERT INTO platform_role_bindings (user_id, role, scope_json, granted_by, granted_at_ms, revoked_at_ms) \
             VALUES ($1, $2, $3, $4, $5, NULL) \
             ON CONFLICT (user_id) DO UPDATE SET \
               role = EXCLUDED.role, \
               scope_json = EXCLUDED.scope_json, \
               granted_by = EXCLUDED.granted_by, \
               granted_at_ms = EXCLUDED.granted_at_ms, \
               revoked_at_ms = NULL",
        )
        .bind(user_id)
        .bind(role.as_str())
        .bind(scope)
        .bind(granted_by)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("set platform role", e))?;
        Ok(PlatformRoleBinding {
            user_id: user_id.to_string(),
            role,
            allowed_namespaces,
            granted_by: granted_by.to_string(),
            granted_at_ms: now,
        })
    }

    pub(crate) async fn pg_revoke_platform_role(&self, user_id: &str) -> GovernanceResult<bool> {
        let now = now_ms();
        let res = sqlx::query(
            "UPDATE platform_role_bindings SET revoked_at_ms = $2 WHERE user_id = $1 AND revoked_at_ms IS NULL",
        )
        .bind(user_id)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("revoke platform role", e))?;
        if res.rows_affected() > 0 {
            return Ok(true);
        }
        // If no explicit binding row existed yet, tombstone legacy `memberships.role = 'superadmin'`
        // so revoking a bootstrap superadmin prevents fallback restoration.
        let tombstone = sqlx::query(
            "INSERT INTO platform_role_bindings (user_id, role, scope_json, granted_by, granted_at_ms, revoked_at_ms) \
             SELECT $1, 'platform_superadmin', '{}'::jsonb, 'system:revoke', $2, $2 \
             WHERE EXISTS (SELECT 1 FROM memberships WHERE user_id = $1 AND role = 'superadmin') \
             ON CONFLICT (user_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("tombstone legacy superadmin platform role", e))?;
        Ok(tombstone.rows_affected() > 0)
    }
}
