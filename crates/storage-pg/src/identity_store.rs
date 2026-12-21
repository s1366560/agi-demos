//! Multi-replica PostgreSQL identity store backed by the canonical
//! `tenants`, `users`, `memberships`, and `api_keys` tables (`0001_initial_schema.sql`).

use agistack_core::ports::{CoreError, CoreResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::sql_util::{normalize_tenant, now_epoch_ms};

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
    pub scopes: Vec<String>,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

/// PostgreSQL-backed identity, membership, and API key store shared across Cloud replicas.
#[derive(Clone)]
pub struct PgIdentityStore {
    pool: PgPool,
}

impl PgIdentityStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn upsert_tenant(
        &self,
        id: &str,
        name: &str,
        slug: &str,
        plan: &str,
    ) -> CoreResult<PgTenantRow> {
        let tenant_id = normalize_tenant(id);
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
        .bind(if plan.trim().is_empty() { "standard" } else { plan.trim() })
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert tenant: {e}")))?;
        Ok(map_tenant(&row))
    }

    pub async fn get_tenant(&self, id: &str) -> CoreResult<Option<PgTenantRow>> {
        let row = sqlx::query(
            "SELECT id, name, slug, plan, settings_json, created_at_ms, updated_at_ms
             FROM tenants WHERE id = $1",
        )
        .bind(normalize_tenant(id))
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg get tenant: {e}")))?;
        Ok(row.as_ref().map(map_tenant))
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
        let now = now_epoch_ms();
        let row = sqlx::query(
            "INSERT INTO users (id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms)
             VALUES ($1, $2, $3, $4, TRUE, $5, $5)
             RETURNING id, email, password_hash, display_name, is_active, created_at_ms, updated_at_ms",
        )
        .bind(id.trim())
        .bind(&normalized_email)
        .bind(password_hash)
        .bind(display_name.trim())
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg create user: {e}")))?;
        Ok(map_user(&row))
    }

    pub async fn get_user_by_email(&self, email: &str) -> CoreResult<Option<PgUserRow>> {
        let normalized = email.trim().to_ascii_lowercase();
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

    pub async fn upsert_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: &str,
    ) -> CoreResult<PgMembershipRow> {
        let now = now_epoch_ms();
        let row = sqlx::query(
            "INSERT INTO memberships (tenant_id, user_id, role, created_at_ms)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (tenant_id, user_id) DO UPDATE SET role = EXCLUDED.role
             RETURNING tenant_id, user_id, role, created_at_ms",
        )
        .bind(normalize_tenant(tenant_id))
        .bind(user_id.trim())
        .bind(role.trim())
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg upsert membership: {e}")))?;
        Ok(PgMembershipRow {
            tenant_id: row.get("tenant_id"),
            user_id: row.get("user_id"),
            role: row.get("role"),
            created_at_ms: row.get("created_at_ms"),
        })
    }

    pub async fn list_memberships_for_user(
        &self,
        user_id: &str,
    ) -> CoreResult<Vec<PgMembershipRow>> {
        let rows = sqlx::query(
            "SELECT tenant_id, user_id, role, created_at_ms
             FROM memberships WHERE user_id = $1 ORDER BY created_at_ms ASC",
        )
        .bind(user_id.trim())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg list memberships: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|r| PgMembershipRow {
                tenant_id: r.get("tenant_id"),
                user_id: r.get("user_id"),
                role: r.get("role"),
                created_at_ms: r.get("created_at_ms"),
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_api_key(
        &self,
        id: &str,
        tenant_id: &str,
        user_id: &str,
        name: &str,
        key_prefix: &str,
        key_hash: &str,
        scopes: &[String],
        expires_at_ms: Option<i64>,
    ) -> CoreResult<PgApiKeyRow> {
        let now = now_epoch_ms();
        let scopes_json = serde_json::to_value(scopes)
            .map_err(|e| CoreError::Storage(format!("serialize api key scopes: {e}")))?;
        let row = sqlx::query(
            "INSERT INTO api_keys
                (id, tenant_id, user_id, name, key_prefix, key_hash, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, $9)
             RETURNING id, tenant_id, user_id, name, key_prefix, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms",
        )
        .bind(id.trim())
        .bind(normalize_tenant(tenant_id))
        .bind(user_id.trim())
        .bind(name.trim())
        .bind(key_prefix.trim())
        .bind(key_hash.trim())
        .bind(scopes_json)
        .bind(expires_at_ms)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg create api key: {e}")))?;
        Ok(map_api_key(&row))
    }

    pub async fn verify_api_key_hash(&self, key_hash: &str) -> CoreResult<Option<PgApiKeyRow>> {
        let now = now_epoch_ms();
        let row = sqlx::query(
            "SELECT id, tenant_id, user_id, name, key_prefix, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms
             FROM api_keys
             WHERE key_hash = $1
               AND revoked_at_ms IS NULL
               AND (expires_at_ms IS NULL OR expires_at_ms > $2)",
        )
        .bind(key_hash.trim())
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg verify api key: {e}")))?;
        Ok(row.as_ref().map(map_api_key))
    }

    pub async fn revoke_api_key(&self, tenant_id: &str, key_id: &str) -> CoreResult<bool> {
        let now = now_epoch_ms();
        let done = sqlx::query(
            "UPDATE api_keys SET revoked_at_ms = $1
             WHERE tenant_id = $2 AND id = $3 AND revoked_at_ms IS NULL",
        )
        .bind(now)
        .bind(normalize_tenant(tenant_id))
        .bind(key_id.trim())
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg revoke api key: {e}")))?;
        Ok(done.rows_affected() > 0)
    }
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

fn map_api_key(row: &sqlx::postgres::PgRow) -> PgApiKeyRow {
    let scopes_val: Value = row.get("scopes_json");
    let scopes = serde_json::from_value(scopes_val).unwrap_or_default();
    PgApiKeyRow {
        id: row.get("id"),
        tenant_id: row.get("tenant_id"),
        user_id: row.get("user_id"),
        name: row.get("name"),
        key_prefix: row.get("key_prefix"),
        scopes,
        expires_at_ms: row.get("expires_at_ms"),
        revoked_at_ms: row.get("revoked_at_ms"),
        created_at_ms: row.get("created_at_ms"),
    }
}
