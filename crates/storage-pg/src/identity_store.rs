//! Multi-replica PostgreSQL identity store backed by the canonical
//! `tenants`, `users`, `memberships`, and `api_keys` tables
//! (`0001_initial_schema.sql` + `0013_cloud_multi_replica_state.sql`).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{normalize_tenant, now_epoch_ms};

pub use crate::identity_store_keys::{
    PgNewApiKey, PgNewDeviceToken, TOKEN_KIND_API_KEY, TOKEN_KIND_DEVICE,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgTenantRow {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub plan: String,
    pub settings_json: Value,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgUserRow {
    pub id: String,
    pub email: String,
    pub password_hash: String,
    pub display_name: String,
    pub is_active: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgMembershipRow {
    pub tenant_id: String,
    pub user_id: String,
    #[serde(default)]
    pub email: String,
    pub role: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgApiKeyRow {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub name: String,
    pub key_prefix: String,
    pub role: String,
    pub token_kind: String,
    pub device_id: Option<String>,
    pub scopes: Vec<String>,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// PostgreSQL-backed identity, membership, API key, and device token store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgIdentityStore {
    pub(crate) pool: PgPool,
}

impl PgIdentityStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Idempotently ensure a tenant exists (matching `TenantUserStore::ensure_tenant`).
    /// Does not overwrite an existing tenant's display name on conflict.
    pub async fn ensure_tenant(&self, id: &str, name: &str) -> CoreResult<PgTenantRow> {
        let clean_id = validate_and_normalize_tenant_id(id)?;
        let clean_name = if name.trim().is_empty() {
            clean_id.clone()
        } else {
            name.trim().to_string()
        };
        let now = now_epoch_ms();
        sqlx::query(
            "INSERT INTO tenants (id, name, slug, plan, settings_json, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, 'standard', '{}'::jsonb, $4, $4)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&clean_id)
        .bind(&clean_name)
        .bind(&clean_id)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg ensure tenant insert: {e}")))?;

        let row = sqlx::query(
            "SELECT id, name, slug, plan, settings_json, created_at_ms, updated_at_ms
             FROM tenants WHERE id = $1",
        )
        .bind(&clean_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg ensure tenant load: {e}")))?;
        Ok(map_tenant(&row))
    }

    pub async fn upsert_tenant(
        &self,
        id: &str,
        name: &str,
        slug: &str,
        plan: &str,
    ) -> CoreResult<PgTenantRow> {
        let tenant_id = normalize_tenant(id).to_ascii_lowercase();
        let now = now_epoch_ms();
        let row = sqlx::query(
            "INSERT INTO tenants (id, name, slug, plan, settings_json, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, '{}'::jsonb, $5, $5)
             ON CONFLICT (id) DO UPDATE SET
               name = EXCLUDED.name,
               plan = EXCLUDED.plan,
               updated_at_ms = EXCLUDED.updated_at_ms
             RETURNING id, name, slug, plan, settings_json, created_at_ms, updated_at_ms",
        )
        .bind(&tenant_id)
        .bind(name.trim())
        .bind(slug.trim())
        .bind(if plan.trim().is_empty() {
            "standard"
        } else {
            plan.trim()
        })
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert tenant: {e}")))?;
        Ok(map_tenant(&row))
    }

    pub async fn get_tenant(&self, id: &str) -> CoreResult<Option<PgTenantRow>> {
        let clean_id = normalize_tenant(id).to_ascii_lowercase();
        let row = sqlx::query(
            "SELECT id, name, slug, plan, settings_json, created_at_ms, updated_at_ms
             FROM tenants WHERE id = $1",
        )
        .bind(&clean_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get tenant: {e}")))?;
        Ok(row.as_ref().map(map_tenant))
    }

    pub async fn list_tenants(&self) -> CoreResult<Vec<PgTenantRow>> {
        let rows = sqlx::query(
            "SELECT id, name, slug, plan, settings_json, created_at_ms, updated_at_ms
             FROM tenants
             ORDER BY created_at_ms ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list tenants: {e}")))?;
        Ok(rows.iter().map(map_tenant).collect())
    }

    pub async fn create_user(
        &self,
        id: &str,
        email: &str,
        password_hash: &str,
        display_name: &str,
    ) -> CoreResult<PgUserRow> {
        let normalized_email = email.trim().to_ascii_lowercase();
        if normalized_email.is_empty() {
            return Err(CoreError::Plan("user email cannot be empty".into()));
        }
        let clean_id = id.trim();
        if clean_id.is_empty() {
            return Err(CoreError::Plan("user id cannot be empty".into()));
        }
        let now = now_epoch_ms();
        let row = sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, TRUE, $5, $5)
             RETURNING id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms",
        )
        .bind(clean_id)
        .bind(&normalized_email)
        .bind(password_hash)
        .bind(display_name.trim())
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg create user: {e}")))?;
        Ok(map_user(&row))
    }

    /// Atomically ensure the tenant exists, insert the user, and assign their initial membership.
    pub async fn create_user_with_membership(
        &self,
        user_id: &str,
        email: &str,
        password_hash: &str,
        display_name: &str,
        tenant_id: &str,
        role: &str,
    ) -> CoreResult<(PgUserRow, PgMembershipRow)> {
        let clean_user_id = validate_non_empty(user_id, "user id")?;
        let clean_email = validate_and_normalize_email(email)?;
        let clean_tenant = validate_and_normalize_tenant_id(tenant_id)?;
        let clean_role = validate_and_normalize_role(role)?;
        let clean_display = if display_name.trim().is_empty() {
            clean_email.clone()
        } else {
            display_name.trim().to_string()
        };
        let now = now_epoch_ms();

        let mut tx =
            self.pool.begin().await.map_err(|e| {
                CoreError::Storage(format!("pg create user with membership tx: {e}"))
            })?;

        sqlx::query(
            "INSERT INTO tenants (id, name, slug, plan, settings_json, created_at_ms, updated_at_ms)
             VALUES ($1, $1, $1, 'standard', '{}'::jsonb, $2, $2)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&clean_tenant)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg ensure tenant for user: {e}")))?;

        let user_row = sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, TRUE, $5, $5)
             RETURNING id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms",
        )
        .bind(&clean_user_id)
        .bind(&clean_email)
        .bind(password_hash)
        .bind(&clean_display)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg create user '{clean_email}': {e}")))?;

        let mem_row = sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms)
             VALUES ($1, $2, $3, $4)
             RETURNING tenant_id, user_id, role, created_at_ms",
        )
        .bind(&clean_tenant)
        .bind(&clean_user_id)
        .bind(&clean_role)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert initial membership: {e}")))?;

        tx.commit().await.map_err(|e| {
            CoreError::Storage(format!("pg commit create user with membership: {e}"))
        })?;

        let user = map_user(&user_row);
        let membership = PgMembershipRow {
            tenant_id: mem_row.get("tenant_id"),
            user_id: mem_row.get("user_id"),
            email: user.email.clone(),
            role: mem_row.get("role"),
            created_at_ms: mem_row.get("created_at_ms"),
        };
        Ok((user, membership))
    }

    /// Race-free multi-replica initial admin bootstrap serialized via
    /// `pg_advisory_xact_lock(hashtext('agistack_bootstrap_admin'))`.
    ///
    /// Returns `Ok(true)` iff the `users` table was empty and this call created
    /// the bootstrap admin account; returns `Ok(false)` if any user already exists.
    pub async fn bootstrap_admin_if_empty(
        &self,
        user_id: &str,
        email: &str,
        password_hash: &str,
        display_name: &str,
        tenant_id: &str,
        role: &str,
    ) -> CoreResult<bool> {
        let clean_user_id = validate_non_empty(user_id, "user id")?;
        let clean_email = validate_and_normalize_email(email)?;
        let clean_tenant = validate_and_normalize_tenant_id(tenant_id)?;
        let clean_role = validate_and_normalize_role(role)?;
        let clean_display = if display_name.trim().is_empty() {
            clean_email.clone()
        } else {
            display_name.trim().to_string()
        };
        let now = now_epoch_ms();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg bootstrap admin tx: {e}")))?;

        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('agistack_bootstrap_admin'))")
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg bootstrap admin lock: {e}")))?;

        let existing_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg bootstrap admin count users: {e}")))?;

        if existing_count > 0 {
            tx.commit()
                .await
                .map_err(|e| CoreError::Storage(format!("pg bootstrap admin commit skip: {e}")))?;
            return Ok(false);
        }

        sqlx::query(
            "INSERT INTO tenants (id, name, slug, plan, settings_json, created_at_ms, updated_at_ms)
             VALUES ($1, $1, $1, 'standard', '{}'::jsonb, $2, $2)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&clean_tenant)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg bootstrap admin ensure tenant: {e}")))?;

        sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, TRUE, $5, $5)",
        )
        .bind(&clean_user_id)
        .bind(&clean_email)
        .bind(password_hash)
        .bind(&clean_display)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg bootstrap admin insert user: {e}")))?;

        sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&clean_tenant)
        .bind(&clean_user_id)
        .bind(&clean_role)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg bootstrap admin insert membership: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg bootstrap admin commit: {e}")))?;
        Ok(true)
    }

    pub async fn get_user_by_email(&self, email: &str) -> CoreResult<Option<PgUserRow>> {
        let normalized = email.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms
             FROM users WHERE email = $1",
        )
        .bind(normalized)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get user by email: {e}")))?;
        Ok(row.as_ref().map(map_user))
    }

    pub async fn get_user_by_id(&self, user_id: &str) -> CoreResult<Option<PgUserRow>> {
        let clean_id = user_id.trim();
        if clean_id.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms
             FROM users WHERE id = $1",
        )
        .bind(clean_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get user by id: {e}")))?;
        Ok(row.as_ref().map(map_user))
    }

    pub async fn list_users(&self) -> CoreResult<Vec<PgUserRow>> {
        let rows = sqlx::query(
            "SELECT id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms
             FROM users
             ORDER BY created_at_ms ASC, id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list users: {e}")))?;
        Ok(rows.iter().map(map_user).collect())
    }

    pub async fn list_users_for_tenant(&self, tenant_id: &str) -> CoreResult<Vec<PgUserRow>> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        if clean_tenant.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT DISTINCT u.id, u.email, u.password_hash, u.display_name, u.is_active, u.created_at_ms, u.updated_at_ms
             FROM users u
             INNER JOIN memberships m ON m.user_id = u.id
             WHERE m.tenant_id = $1
             ORDER BY u.created_at_ms ASC, u.id ASC",
        )
        .bind(&clean_tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list users for tenant: {e}")))?;
        Ok(rows.iter().map(map_user).collect())
    }

    pub async fn upsert_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> CoreResult<PgMembershipRow> {
        let clean_tenant = validate_and_normalize_tenant_id(tenant_id)?;
        let clean_user = validate_non_empty(user_id, "user id")?;
        let clean_role = validate_and_normalize_role(role)?;
        let now = now_epoch_ms();
        let row = sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET role = EXCLUDED.role
             RETURNING tenant_id, user_id, role, created_at_ms",
        )
        .bind(&clean_tenant)
        .bind(&clean_user)
        .bind(&clean_role)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert membership: {e}")))?;

        let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(&clean_user)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| CoreError::Storage(format!("pg load membership email: {e}")))?
            .unwrap_or_default();

        Ok(PgMembershipRow {
            tenant_id: row.get("tenant_id"),
            user_id: row.get("user_id"),
            email,
            role: row.get("role"),
            created_at_ms: row.get("created_at_ms"),
        })
    }

    pub async fn get_membership_role(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> CoreResult<Option<String>> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        let clean_user = user_id.trim();
        if clean_tenant.is_empty() || clean_user.is_empty() {
            return Ok(None);
        }
        let role: Option<String> = sqlx::query_scalar(
            "SELECT role FROM memberships WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(&clean_tenant)
        .bind(clean_user)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get membership role: {e}")))?;
        Ok(role)
    }

    pub async fn user_has_superadmin_role(&self, user_id: &str) -> CoreResult<bool> {
        let clean_user = user_id.trim();
        if clean_user.is_empty() {
            return Ok(false);
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                 SELECT 1 FROM memberships
                 WHERE user_id = $1 AND lower(btrim(role)) = 'superadmin'
             )",
        )
        .bind(clean_user)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg check superadmin role: {e}")))?;
        Ok(exists)
    }

    pub async fn list_memberships(&self, tenant_id: &str) -> CoreResult<Vec<PgMembershipRow>> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        if clean_tenant.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT m.tenant_id, m.user_id, u.email, m.role, m.created_at_ms
             FROM memberships m
             INNER JOIN users u ON u.id = m.user_id
             WHERE m.tenant_id = $1
             ORDER BY m.created_at_ms ASC, m.user_id ASC",
        )
        .bind(&clean_tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list tenant memberships: {e}")))?;
        Ok(rows.iter().map(map_membership).collect())
    }

    pub async fn list_memberships_for_user(
        &self,
        user_id: &str,
    ) -> CoreResult<Vec<PgMembershipRow>> {
        let clean_user = user_id.trim();
        if clean_user.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT m.tenant_id, m.user_id, u.email, m.role, m.created_at_ms
             FROM memberships m
             INNER JOIN users u ON u.id = m.user_id
             WHERE m.user_id = $1
             ORDER BY m.created_at_ms ASC, m.tenant_id ASC",
        )
        .bind(clean_user)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list user memberships: {e}")))?;
        Ok(rows.iter().map(map_membership).collect())
    }

    pub async fn notification_preferences(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
    ) -> CoreResult<Vec<(String, bool, u32)>> {
        let rows = sqlx::query(
            "SELECT plugin_id, enabled, revision FROM host_notification_preferences
             WHERE profile = $1 AND tenant_id = $2 AND user_id = $3
             ORDER BY plugin_id ASC",
        )
        .bind(profile)
        .bind(tenant_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list notification preferences: {e}")))?;
        rows.iter()
            .map(|row| {
                let plugin_id: String = row.get("plugin_id");
                let enabled: bool = row.get("enabled");
                let revision: i64 = row.get("revision");
                let revision = u32::try_from(revision).map_err(|_| {
                    CoreError::Storage("notification preference revision out of range".into())
                })?;
                Ok((plugin_id, enabled, revision))
            })
            .collect()
    }

    pub async fn set_notification_preference(
        &self,
        profile: &str,
        tenant_id: &str,
        user_id: &str,
        plugin_id: &str,
        enabled: bool,
        expected_revision: u32,
    ) -> CoreResult<bool> {
        let res = if expected_revision == 0 {
            sqlx::query(
                "INSERT INTO host_notification_preferences
                 (profile, tenant_id, user_id, plugin_id, enabled, revision)
                 VALUES ($1, $2, $3, $4, $5, 1)
                 ON CONFLICT DO NOTHING",
            )
            .bind(profile)
            .bind(tenant_id)
            .bind(user_id)
            .bind(plugin_id)
            .bind(enabled)
            .execute(&self.pool)
            .await
        } else {
            sqlx::query(
                "UPDATE host_notification_preferences
                 SET enabled = $5, revision = revision + 1
                 WHERE profile = $1 AND tenant_id = $2 AND user_id = $3 AND plugin_id = $4
                   AND revision = $6",
            )
            .bind(profile)
            .bind(tenant_id)
            .bind(user_id)
            .bind(plugin_id)
            .bind(enabled)
            .bind(i64::from(expected_revision))
            .execute(&self.pool)
            .await
        }
        .map_err(|e| CoreError::Storage(format!("pg set notification preference: {e}")))?;
        Ok(res.rows_affected() == 1)
    }
}

pub(crate) fn validate_and_normalize_tenant_id(id: &str) -> CoreResult<String> {
    let clean_id = id.trim().to_ascii_lowercase();
    if clean_id.is_empty() || clean_id.len() > 64 {
        return Err(CoreError::Plan("tenant id must be 1..=64 chars".into()));
    }
    Ok(clean_id)
}

pub(crate) fn validate_and_normalize_email(email: &str) -> CoreResult<String> {
    let clean_email = email.trim().to_ascii_lowercase();
    if clean_email.is_empty() || !clean_email.contains('@') {
        return Err(CoreError::Plan("valid email is required".into()));
    }
    Ok(clean_email)
}

pub(crate) fn validate_and_normalize_role(role: &str) -> CoreResult<String> {
    let clean_role = role.trim().to_ascii_lowercase();
    if clean_role.is_empty() {
        return Err(CoreError::Plan("role cannot be empty".into()));
    }
    Ok(clean_role)
}

pub(crate) fn validate_non_empty(value: &str, field: &str) -> CoreResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Plan(format!("{field} cannot be empty")));
    }
    Ok(trimmed.to_string())
}

fn map_tenant(row: &sqlx::postgres::PgRow) -> PgTenantRow {
    PgTenantRow {
        id: row.get("id"),
        name: row.get("name"),
        slug: row.get("slug"),
        plan: row.get("plan"),
        settings_json: row.get("settings_json"),
        created_at_ms: row.get("created_at_ms"),
        updated_at_ms: row.get("updated_at_ms"),
    }
}

fn map_user(row: &sqlx::postgres::PgRow) -> PgUserRow {
    PgUserRow {
        id: row.get("id"),
        email: row.get("email"),
        password_hash: row.get("password_hash"),
        display_name: row.get("display_name"),
        is_active: row.get("is_active"),
        created_at_ms: row.get("created_at_ms"),
        updated_at_ms: row.get("updated_at_ms"),
    }
}

fn map_membership(row: &sqlx::postgres::PgRow) -> PgMembershipRow {
    PgMembershipRow {
        tenant_id: row.get("tenant_id"),
        user_id: row.get("user_id"),
        email: row.get("email"),
        role: row.get("role"),
        created_at_ms: row.get("created_at_ms"),
    }
}
