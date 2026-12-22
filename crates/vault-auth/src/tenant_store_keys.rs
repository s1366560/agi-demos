//! API key (`as_sk_`) and revocable device token (`as_dev_`) operations on [`TenantUserStore`].

use std::sync::Mutex;

use rusqlite::{params, Connection};

use crate::auth::{
    mint_api_key, mint_device_token, verify_api_key_hash, verify_device_token_hash, MintedApiKey,
    TenantRole,
};
use crate::secrets::{API_KEY_PREFIX, DEVICE_TOKEN_PREFIX};
use crate::tenant_store::{
    now_ms, random_hex_suffix, ApiKeySummary, IdentityBacking, TenantUserStore, VerifiedApiKey,
};

pub(crate) const TOKEN_KIND_API_KEY: &str = "api_key";
pub(crate) const TOKEN_KIND_DEVICE: &str = "device_token";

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

fn revoke_sqlite_key_by_kind(
    conn: &Mutex<Connection>,
    tenant_id: &str,
    key_id: &str,
    caller_user_id: Option<&str>,
    token_kind: &str,
) -> Result<bool, String> {
    let now = now_ms();
    let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
    let changed = match caller_user_id {
        Some(uid) => conn.execute(
            "UPDATE host_api_keys
             SET revoked_at_ms = ?1
             WHERE tenant_id = ?2
               AND id = ?3
               AND user_id = ?4
               AND token_kind = ?5
               AND revoked_at_ms IS NULL",
            params![now, tenant_id, key_id, uid, token_kind],
        ),
        None => conn.execute(
            "UPDATE host_api_keys
             SET revoked_at_ms = ?1
             WHERE tenant_id = ?2
               AND id = ?3
               AND token_kind = ?4
               AND revoked_at_ms IS NULL",
            params![now, tenant_id, key_id, token_kind],
        ),
    }
    .map_err(|e| format!("revoke {token_kind}: {e}"))?;
    Ok(changed > 0)
}

impl TenantUserStore {
    pub fn mint_tenant_api_key(
        &self,
        tenant_id: &str,
        user_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.mint_tenant_api_key(tenant_id, user_id, label, role);
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let minted = mint_api_key();
        let id = format!("key-{}", random_hex_suffix());
        let now = now_ms();
        let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "INSERT INTO host_api_keys
                (id, tenant_id, user_id, label, key_prefix, key_hash, role, created_at_ms, token_kind, device_id, revoked_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, NULL)",
            params![
                id,
                tenant_id,
                user_id,
                label,
                minted.key_prefix,
                minted.key_hash,
                role.as_str(),
                now,
                TOKEN_KIND_API_KEY,
            ],
        )
        .map_err(|e| format!("insert api key: {e}"))?;

        Ok((
            ApiKeySummary {
                id,
                tenant_id: tenant_id.to_string(),
                user_id: user_id.to_string(),
                label: label.to_string(),
                key_prefix: minted.key_prefix.clone(),
                role,
                created_at_ms: now,
            },
            minted,
        ))
    }

    /// Mint a revocable `as_dev_` token scoped to `(tenant_id, user_id, device_id)`.
    /// Atomically rotates (revokes) any prior active device token for the same device.
    pub fn mint_device_token(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.mint_device_token(tenant_id, user_id, device_id, label, role);
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let clean_device_id = validate_device_id(device_id)?;
        let clean_label = if label.trim().is_empty() {
            clean_device_id.clone()
        } else {
            label.trim().to_string()
        };
        let minted = mint_device_token();
        let id = format!("devk-{}", random_hex_suffix());
        let now = now_ms();
        let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "UPDATE host_api_keys
             SET revoked_at_ms = ?1
             WHERE tenant_id = ?2
               AND user_id = ?3
               AND device_id = ?4
               AND token_kind = ?5
               AND revoked_at_ms IS NULL",
            params![now, tenant_id, user_id, clean_device_id, TOKEN_KIND_DEVICE],
        )
        .map_err(|e| format!("rotate prior device tokens: {e}"))?;
        conn.execute(
            "INSERT INTO host_api_keys
                (id, tenant_id, user_id, label, key_prefix, key_hash, role, created_at_ms, token_kind, device_id, revoked_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, NULL)",
            params![
                id,
                tenant_id,
                user_id,
                clean_label,
                minted.key_prefix,
                minted.key_hash,
                role.as_str(),
                now,
                TOKEN_KIND_DEVICE,
                clean_device_id,
            ],
        )
        .map_err(|e| format!("insert device token: {e}"))?;

        Ok((
            ApiKeySummary {
                id,
                tenant_id: tenant_id.to_string(),
                user_id: user_id.to_string(),
                label: clean_label,
                key_prefix: minted.key_prefix.clone(),
                role,
                created_at_ms: now,
            },
            minted,
        ))
    }

    pub fn verify_api_key(&self, raw_key: &str) -> Option<VerifiedApiKey> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => return backend.verify_api_key(raw_key),
            IdentityBacking::Sqlite(conn) => conn,
        };
        if !raw_key.starts_with(API_KEY_PREFIX) {
            return None;
        }
        let now = now_ms();
        let conn = conn.lock().ok()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, tenant_id, user_id, label, key_hash, role, token_kind, device_id
                 FROM host_api_keys
                 WHERE token_kind = ?1
                   AND revoked_at_ms IS NULL
                   AND (expires_at_ms IS NULL OR expires_at_ms > ?2)",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![TOKEN_KIND_API_KEY, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .ok()?;
        for row in rows.flatten() {
            let (id, tenant_id, user_id, label, hash, role_str, token_kind, device_id) = row;
            if verify_api_key_hash(raw_key, &hash) {
                return Some(VerifiedApiKey {
                    id,
                    tenant_id,
                    user_id,
                    label,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Member),
                    token_kind,
                    device_id,
                });
            }
        }
        None
    }

    pub fn verify_device_token(&self, raw_token: &str) -> Option<VerifiedApiKey> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => return backend.verify_device_token(raw_token),
            IdentityBacking::Sqlite(conn) => conn,
        };
        if !raw_token.starts_with(DEVICE_TOKEN_PREFIX) {
            return None;
        }
        let now = now_ms();
        let conn = conn.lock().ok()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, tenant_id, user_id, label, key_hash, role, token_kind, device_id
                 FROM host_api_keys
                 WHERE token_kind = ?1
                   AND revoked_at_ms IS NULL
                   AND (expires_at_ms IS NULL OR expires_at_ms > ?2)",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![TOKEN_KIND_DEVICE, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .ok()?;
        for row in rows.flatten() {
            let (id, tenant_id, user_id, label, hash, role_str, token_kind, device_id) = row;
            if verify_device_token_hash(raw_token, &hash) {
                return Some(VerifiedApiKey {
                    id,
                    tenant_id,
                    user_id,
                    label,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Member),
                    token_kind,
                    device_id,
                });
            }
        }
        None
    }

    /// Revoke an active tenant API key (`token_kind = 'api_key'`) by ID within `tenant_id`.
    /// When `caller_user_id` is `Some(uid)`, only keys owned by that user can be revoked.
    pub fn revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        match &self.backing {
            IdentityBacking::External(backend) => {
                backend.revoke_api_key(tenant_id, key_id, caller_user_id)
            }
            IdentityBacking::Sqlite(conn) => revoke_sqlite_key_by_kind(
                conn,
                tenant_id,
                key_id,
                caller_user_id,
                TOKEN_KIND_API_KEY,
            ),
        }
    }

    /// Revoke an active device token (`token_kind = 'device_token'`) by ID within `tenant_id`.
    /// When `caller_user_id` is `Some(uid)`, only device tokens owned by that user can be revoked.
    pub fn revoke_device_token(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        match &self.backing {
            IdentityBacking::External(backend) => {
                backend.revoke_device_token(tenant_id, key_id, caller_user_id)
            }
            IdentityBacking::Sqlite(conn) => revoke_sqlite_key_by_kind(
                conn,
                tenant_id,
                key_id,
                caller_user_id,
                TOKEN_KIND_DEVICE,
            ),
        }
    }

    /// Revoke all active `as_dev_` device tokens for `(tenant_id, user_id, device_id)`.
    pub fn revoke_device_tokens(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
    ) -> Result<usize, String> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.revoke_device_tokens(tenant_id, user_id, device_id);
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let now = now_ms();
        let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
        let changed = conn
            .execute(
                "UPDATE host_api_keys
                 SET revoked_at_ms = ?1
                 WHERE tenant_id = ?2
                   AND user_id = ?3
                   AND device_id = ?4
                   AND token_kind = ?5
                   AND revoked_at_ms IS NULL",
                params![now, tenant_id, user_id, device_id, TOKEN_KIND_DEVICE],
            )
            .map_err(|e| format!("revoke device tokens: {e}"))?;
        Ok(changed)
    }

    pub fn list_api_keys(&self, tenant_id: &str) -> Result<Vec<ApiKeySummary>, String> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => return backend.list_api_keys(tenant_id),
            IdentityBacking::Sqlite(conn) => conn,
        };
        let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, tenant_id, user_id, label, key_prefix, role, created_at_ms
                 FROM host_api_keys
                 WHERE tenant_id = ?1 AND token_kind = ?2 AND revoked_at_ms IS NULL
                 ORDER BY created_at_ms DESC",
            )
            .map_err(|e| format!("prepare list_api_keys: {e}"))?;
        let rows = stmt
            .query_map(params![tenant_id, TOKEN_KIND_API_KEY], |r| {
                let role_str: String = r.get(5)?;
                Ok(ApiKeySummary {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    user_id: r.get(2)?,
                    label: r.get(3)?,
                    key_prefix: r.get(4)?,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Member),
                    created_at_ms: r.get(6)?,
                })
            })
            .map_err(|e| format!("query list_api_keys: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read api key row: {e}"))?);
        }
        Ok(out)
    }

    pub fn list_device_tokens_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<ApiKeySummary>, String> {
        let conn = match &self.backing {
            IdentityBacking::External(backend) => {
                return backend.list_device_tokens_for_user(tenant_id, user_id);
            }
            IdentityBacking::Sqlite(conn) => conn,
        };
        let conn = conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, tenant_id, user_id, label, key_prefix, role, created_at_ms
                 FROM host_api_keys
                 WHERE tenant_id = ?1
                   AND user_id = ?2
                   AND token_kind = ?3
                   AND revoked_at_ms IS NULL
                 ORDER BY created_at_ms DESC",
            )
            .map_err(|e| format!("prepare list_device_tokens_for_user: {e}"))?;
        let rows = stmt
            .query_map(params![tenant_id, user_id, TOKEN_KIND_DEVICE], |r| {
                let role_str: String = r.get(5)?;
                Ok(ApiKeySummary {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    user_id: r.get(2)?,
                    label: r.get(3)?,
                    key_prefix: r.get(4)?,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Member),
                    created_at_ms: r.get(6)?,
                })
            })
            .map_err(|e| format!("query list_device_tokens_for_user: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read device token row: {e}"))?);
        }
        Ok(out)
    }
}
