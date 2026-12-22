//! API key (`as_sk_`) and revocable device token (`as_dev_`) operations on [`PgIdentityStore`].

use agistack_core::ports::{CoreError, CoreResult};
use serde_json::Value;
use sqlx::Row;

use crate::identity_store::{
    validate_and_normalize_role, validate_and_normalize_tenant_id, validate_non_empty, PgApiKeyRow,
    PgIdentityStore,
};
use crate::sql_util::{advisory_lock_key, now_epoch_ms};

/// Canonical `token_kind` value for tenant API keys (`as_sk_`).
pub const TOKEN_KIND_API_KEY: &str = "api_key";
/// Canonical `token_kind` value for revocable Cloud-Edge device tokens (`as_dev_`).
pub const TOKEN_KIND_DEVICE: &str = "device_token";

/// Input parameters for [`PgIdentityStore::mint_api_key`].
#[derive(Debug, Clone, Copy)]
pub struct PgNewApiKey<'a> {
    pub id: &'a str,
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub label: &'a str,
    pub key_prefix: &'a str,
    pub key_hash: &'a str,
    pub role: &'a str,
    pub scopes: &'a [String],
    pub expires_at_ms: Option<i64>,
}

/// Input parameters for [`PgIdentityStore::mint_device_token`].
#[derive(Debug, Clone, Copy)]
pub struct PgNewDeviceToken<'a> {
    pub id: &'a str,
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub label: &'a str,
    pub key_prefix: &'a str,
    pub key_hash: &'a str,
    pub role: &'a str,
    pub expires_at_ms: Option<i64>,
}

impl PgIdentityStore {
    /// Insert a new tenant API key (`token_kind = 'api_key'`).
    pub async fn mint_api_key(&self, req: PgNewApiKey<'_>) -> CoreResult<PgApiKeyRow> {
        let clean_id = validate_non_empty(req.id, "api key id")?;
        let clean_tenant = validate_and_normalize_tenant_id(req.tenant_id)?;
        let clean_user = validate_non_empty(req.user_id, "user id")?;
        let clean_prefix = validate_non_empty(req.key_prefix, "key prefix")?;
        let clean_hash = validate_non_empty(req.key_hash, "key hash")?;
        let clean_role = validate_and_normalize_role(req.role)?;
        let clean_label = req.label.trim();
        let now = now_epoch_ms();
        let scopes_json = serde_json::to_value(req.scopes)
            .map_err(|e| CoreError::Storage(format!("serialize api key scopes: {e}")))?;

        let row = sqlx::query(
            "INSERT INTO api_keys
                (id, tenant_id, user_id, name, key_prefix, key_hash, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, $9, $10, NULL, $11)
             RETURNING id, tenant_id, user_id, name, key_prefix, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms",
        )
        .bind(&clean_id)
        .bind(&clean_tenant)
        .bind(&clean_user)
        .bind(clean_label)
        .bind(&clean_prefix)
        .bind(&clean_hash)
        .bind(&clean_role)
        .bind(TOKEN_KIND_API_KEY)
        .bind(scopes_json)
        .bind(req.expires_at_ms)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg mint api key: {e}")))?;
        Ok(map_api_key(&row))
    }

    /// Atomically rotate (revoke) any prior active device tokens for `(tenant_id, user_id, device_id)`
    /// and insert the newly minted device token (`token_kind = 'device_token'`) in a single transaction.
    pub async fn mint_device_token(&self, req: PgNewDeviceToken<'_>) -> CoreResult<PgApiKeyRow> {
        let clean_id = validate_non_empty(req.id, "device token id")?;
        let clean_tenant = validate_and_normalize_tenant_id(req.tenant_id)?;
        let clean_user = validate_non_empty(req.user_id, "user id")?;
        let clean_device_id = validate_device_id(req.device_id)?;
        let clean_prefix = validate_non_empty(req.key_prefix, "key prefix")?;
        let clean_hash = validate_non_empty(req.key_hash, "key hash")?;
        let clean_role = validate_and_normalize_role(req.role)?;
        let clean_label = if req.label.trim().is_empty() {
            clean_device_id.clone()
        } else {
            req.label.trim().to_string()
        };
        let now = now_epoch_ms();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| CoreError::Storage(format!("pg mint device token tx: {e}")))?;

        let lock_key = advisory_lock_key(&format!("{clean_tenant}:{clean_user}"), &clean_device_id);
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .execute(&mut *tx)
            .await
            .map_err(|e| CoreError::Storage(format!("pg mint device token lock: {e}")))?;

        sqlx::query(
            "UPDATE api_keys
             SET revoked_at_ms = $1
             WHERE tenant_id = $2
               AND user_id = $3
               AND device_id = $4
               AND token_kind = $5
               AND revoked_at_ms IS NULL",
        )
        .bind(now)
        .bind(&clean_tenant)
        .bind(&clean_user)
        .bind(&clean_device_id)
        .bind(TOKEN_KIND_DEVICE)
        .execute(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg rotate prior device tokens: {e}")))?;

        let row = sqlx::query(
            "INSERT INTO api_keys
                (id, tenant_id, user_id, name, key_prefix, key_hash, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, '[]'::jsonb, $10, NULL, $11)
             RETURNING id, tenant_id, user_id, name, key_prefix, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms",
        )
        .bind(&clean_id)
        .bind(&clean_tenant)
        .bind(&clean_user)
        .bind(&clean_label)
        .bind(&clean_prefix)
        .bind(&clean_hash)
        .bind(&clean_role)
        .bind(TOKEN_KIND_DEVICE)
        .bind(&clean_device_id)
        .bind(req.expires_at_ms)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| CoreError::Storage(format!("pg insert device token: {e}")))?;

        tx.commit()
            .await
            .map_err(|e| CoreError::Storage(format!("pg commit mint device token: {e}")))?;
        Ok(map_api_key(&row))
    }

    /// Indexed O(1) lookup by `key_hash` + `token_kind` enforcing non-revoked and non-expired state,
    /// followed by constant-time hash comparison.
    pub async fn verify_key_by_hash(
        &self,
        key_hash: &str,
        token_kind: &str,
    ) -> CoreResult<Option<PgApiKeyRow>> {
        let clean_hash = key_hash.trim();
        let clean_kind = token_kind.trim();
        if clean_hash.is_empty() || clean_kind.is_empty() {
            return Ok(None);
        }
        let now = now_epoch_ms();
        let row = sqlx::query(
            "SELECT id, tenant_id, user_id, name, key_prefix, key_hash, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms
             FROM api_keys
             WHERE key_hash = $1
               AND token_kind = $2
               AND revoked_at_ms IS NULL
               AND (expires_at_ms IS NULL OR expires_at_ms > $3)",
        )
        .bind(clean_hash)
        .bind(clean_kind)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg verify key by hash: {e}")))?;

        let Some(row) = row else {
            return Ok(None);
        };
        let stored_hash: String = row.get("key_hash");
        if !constant_time_eq(stored_hash.as_bytes(), clean_hash.as_bytes()) {
            return Ok(None);
        }
        Ok(Some(map_api_key(&row)))
    }

    /// Revoke an active key of `token_kind` by `(tenant_id, key_id)`, optionally restricted to `caller_user_id`.
    pub async fn revoke_key_by_kind(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
        token_kind: &str,
    ) -> CoreResult<bool> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        let clean_key = key_id.trim();
        let clean_kind = token_kind.trim();
        if clean_tenant.is_empty() || clean_key.is_empty() || clean_kind.is_empty() {
            return Ok(false);
        }
        let now = now_epoch_ms();
        let done = match caller_user_id {
            Some(uid) => {
                let clean_uid = uid.trim();
                if clean_uid.is_empty() {
                    return Ok(false);
                }
                sqlx::query(
                    "UPDATE api_keys
                     SET revoked_at_ms = $1
                     WHERE tenant_id = $2
                       AND id = $3
                       AND user_id = $4
                       AND token_kind = $5
                       AND revoked_at_ms IS NULL",
                )
                .bind(now)
                .bind(&clean_tenant)
                .bind(clean_key)
                .bind(clean_uid)
                .bind(clean_kind)
                .execute(&self.pool)
                .await
            }
            None => {
                sqlx::query(
                    "UPDATE api_keys
                     SET revoked_at_ms = $1
                     WHERE tenant_id = $2
                       AND id = $3
                       AND token_kind = $4
                       AND revoked_at_ms IS NULL",
                )
                .bind(now)
                .bind(&clean_tenant)
                .bind(clean_key)
                .bind(clean_kind)
                .execute(&self.pool)
                .await
            }
        }
        .map_err(|e| CoreError::Storage(format!("pg revoke {clean_kind}: {e}")))?;
        Ok(done.rows_affected() > 0)
    }

    /// Revoke all active device tokens for `(tenant_id, user_id, device_id)`.
    pub async fn revoke_device_tokens(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
    ) -> CoreResult<usize> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        let clean_user = user_id.trim();
        let clean_device = device_id.trim();
        if clean_tenant.is_empty() || clean_user.is_empty() || clean_device.is_empty() {
            return Ok(0);
        }
        let now = now_epoch_ms();
        let done = sqlx::query(
            "UPDATE api_keys
             SET revoked_at_ms = $1
             WHERE tenant_id = $2
               AND user_id = $3
               AND device_id = $4
               AND token_kind = $5
               AND revoked_at_ms IS NULL",
        )
        .bind(now)
        .bind(&clean_tenant)
        .bind(clean_user)
        .bind(clean_device)
        .bind(TOKEN_KIND_DEVICE)
        .execute(&self.pool)
        .await
        .map_err(|e| CoreError::Storage(format!("pg revoke device tokens: {e}")))?;
        Ok(done.rows_affected() as usize)
    }

    /// List active (non-revoked) keys for `tenant_id` filtered by `token_kind` and optional `user_id`.
    pub async fn list_keys_by_kind(
        &self,
        tenant_id: &str,
        user_id: Option<&str>,
        token_kind: &str,
    ) -> CoreResult<Vec<PgApiKeyRow>> {
        let clean_tenant = tenant_id.trim().to_ascii_lowercase();
        let clean_kind = token_kind.trim();
        if clean_tenant.is_empty() || clean_kind.is_empty() {
            return Ok(Vec::new());
        }
        let rows = match user_id {
            Some(uid) => {
                let clean_uid = uid.trim();
                if clean_uid.is_empty() {
                    return Ok(Vec::new());
                }
                sqlx::query(
                    "SELECT id, tenant_id, user_id, name, key_prefix, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms
                     FROM api_keys
                     WHERE tenant_id = $1
                       AND user_id = $2
                       AND token_kind = $3
                       AND revoked_at_ms IS NULL
                     ORDER BY created_at_ms DESC, id ASC",
                )
                .bind(&clean_tenant)
                .bind(clean_uid)
                .bind(clean_kind)
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sqlx::query(
                    "SELECT id, tenant_id, user_id, name, key_prefix, role, token_kind, device_id, scopes_json, expires_at_ms, revoked_at_ms, created_at_ms
                     FROM api_keys
                     WHERE tenant_id = $1
                       AND token_kind = $2
                       AND revoked_at_ms IS NULL
                     ORDER BY created_at_ms DESC, id ASC",
                )
                .bind(&clean_tenant)
                .bind(clean_kind)
                .fetch_all(&self.pool)
                .await
            }
        }
        .map_err(|e| CoreError::Storage(format!("pg list keys by kind: {e}")))?;
        Ok(rows.iter().map(map_api_key).collect())
    }

    /// Legacy compatibility wrapper delegating to [`Self::mint_api_key`] with default role `"member"`.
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
        self.mint_api_key(PgNewApiKey {
            id,
            tenant_id,
            user_id,
            label: name,
            key_prefix,
            key_hash,
            role: "member",
            scopes,
            expires_at_ms,
        })
        .await
    }

    /// Legacy compatibility wrapper verifying an `api_key` hash.
    pub async fn verify_api_key_hash(&self, key_hash: &str) -> CoreResult<Option<PgApiKeyRow>> {
        self.verify_key_by_hash(key_hash, TOKEN_KIND_API_KEY).await
    }

    /// Legacy compatibility wrapper revoking an `api_key` by `(tenant_id, key_id)`.
    pub async fn revoke_api_key(&self, tenant_id: &str, key_id: &str) -> CoreResult<bool> {
        self.revoke_key_by_kind(tenant_id, key_id, None, TOKEN_KIND_API_KEY)
            .await
    }
}

pub(crate) fn validate_device_id(raw: &str) -> CoreResult<String> {
    let trimmed = raw.trim();
    if !(1..=128).contains(&trimmed.len()) {
        return Err(CoreError::Plan(
            "device_id must be 1..=128 characters".into(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(CoreError::Plan(
            "device_id contains invalid characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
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
        role: row.get("role"),
        token_kind: row.get("token_kind"),
        device_id: row.get("device_id"),
        scopes,
        expires_at_ms: row.get("expires_at_ms"),
        revoked_at_ms: row.get("revoked_at_ms"),
        created_at_ms: row.get("created_at_ms"),
    }
}
