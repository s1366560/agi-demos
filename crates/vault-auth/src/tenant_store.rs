//! Host-owned Multi-Tenant, User, Membership, and API Key store backed by SQLite
//! (or in-memory SQLite for tests).
//!
//! Strictly a Host identity responsibility: zero business domain logic.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::auth::{mint_api_key, verify_api_key_hash, MintedApiKey, TenantRole};
use crate::secrets::{hash_password, verify_password};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantRecord {
    pub id: String,
    pub name: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRecord {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantMembershipRecord {
    pub tenant_id: String,
    pub user_id: String,
    pub email: String,
    pub role: TenantRole,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeySummary {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub label: String,
    pub key_prefix: String,
    pub role: TenantRole,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedApiKey {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub role: TenantRole,
    pub label: String,
}

#[derive(Clone)]
pub struct TenantUserStore {
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for TenantUserStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TenantUserStore").finish()
    }
}

impl TenantUserStore {
    pub fn open_file(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create identity store dir: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("open identity db: {e}"))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("open memory db: {e}"))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS host_tenants (
                 id TEXT PRIMARY KEY NOT NULL,
                 name TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS host_users (
                 id TEXT PRIMARY KEY NOT NULL,
                 email TEXT UNIQUE NOT NULL,
                 display_name TEXT NOT NULL,
                 password_hash TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS host_memberships (
                 tenant_id TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 role TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (tenant_id, user_id),
                 FOREIGN KEY (tenant_id) REFERENCES host_tenants(id) ON DELETE CASCADE,
                 FOREIGN KEY (user_id) REFERENCES host_users(id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS host_api_keys (
                 id TEXT PRIMARY KEY NOT NULL,
                 tenant_id TEXT NOT NULL,
                 user_id TEXT NOT NULL,
                 label TEXT NOT NULL,
                 key_prefix TEXT NOT NULL,
                 key_hash TEXT NOT NULL,
                 role TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );",
        )
        .map_err(|e| format!("init host identity schema: {e}"))?;

        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        let _ = store.ensure_tenant("default", "Default Workspace Tenant");
        Ok(store)
    }

    pub fn ensure_tenant(&self, id: &str, name: &str) -> Result<TenantRecord, String> {
        let clean_id = id.trim().to_ascii_lowercase();
        if clean_id.is_empty() || clean_id.len() > 64 {
            return Err("tenant id must be 1..=64 chars".into());
        }
        let clean_name = if name.trim().is_empty() {
            clean_id.clone()
        } else {
            name.trim().to_string()
        };
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "INSERT OR IGNORE INTO host_tenants (id, name, created_at_ms) VALUES (?1, ?2, ?3)",
            params![clean_id, clean_name, now],
        )
        .map_err(|e| format!("insert tenant: {e}"))?;
        conn.query_row(
            "SELECT id, name, created_at_ms FROM host_tenants WHERE id = ?1",
            params![clean_id],
            |r| {
                Ok(TenantRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at_ms: r.get(2)?,
                })
            },
        )
        .map_err(|e| format!("load tenant: {e}"))
    }

    pub fn list_tenants(&self) -> Result<Vec<TenantRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare("SELECT id, name, created_at_ms FROM host_tenants ORDER BY created_at_ms ASC")
            .map_err(|e| format!("prepare list_tenants: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(TenantRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_at_ms: r.get(2)?,
                })
            })
            .map_err(|e| format!("query list_tenants: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read tenant row: {e}"))?);
        }
        Ok(out)
    }

    pub fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<(UserRecord, TenantMembershipRecord), String> {
        let clean_email = email.trim().to_ascii_lowercase();
        if clean_email.is_empty() || !clean_email.contains('@') {
            return Err("valid email is required".into());
        }
        if password.trim().len() < 4 {
            return Err("password must contain at least 4 non-whitespace characters".into());
        }
        let tenant = self.ensure_tenant(tenant_id, tenant_id)?;
        let password_hash = hash_password(password).map_err(|e| format!("hash password: {e}"))?;
        let user_id = format!("usr-{}", random_hex_suffix());
        let display = if display_name.trim().is_empty() {
            clean_email.clone()
        } else {
            display_name.trim().to_string()
        };
        let now = now_ms();

        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "INSERT INTO host_users (id, email, display_name, password_hash, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![user_id, clean_email, display, password_hash, now],
        )
        .map_err(|e| format!("create user '{}': {e}", clean_email))?;

        conn.execute(
            "INSERT INTO host_memberships (tenant_id, user_id, role, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![tenant.id, user_id, role.as_str(), now],
        )
        .map_err(|e| format!("insert membership: {e}"))?;

        Ok((
            UserRecord {
                id: user_id.clone(),
                email: clean_email.clone(),
                display_name: display,
                created_at_ms: now,
            },
            TenantMembershipRecord {
                tenant_id: tenant.id,
                user_id,
                email: clean_email,
                role,
                created_at_ms: now,
            },
        ))
    }

    /// Explicitly bootstrap the initial administrative account when the identity store is empty.
    /// Returns `Ok(true)` if a new account was created, `Ok(false)` if users already exist.
    pub fn bootstrap_admin_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<bool, String> {
        let existing_count: i64 = {
            let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
            conn.query_row("SELECT COUNT(*) FROM host_users", [], |r| r.get(0))
                .unwrap_or(0)
        };
        if existing_count > 0 {
            return Ok(false);
        }
        let _ = self.create_user(email, display_name, password, tenant_id, role)?;
        Ok(true)
    }

    /// Explicitly bootstrap the initial platform superadmin account when the identity store is empty.
    /// Returns `Ok(true)` if a new superadmin account was created, `Ok(false)` if users already exist.
    pub fn bootstrap_superadmin_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
    ) -> Result<bool, String> {
        self.bootstrap_admin_if_empty(
            email,
            display_name,
            password,
            tenant_id,
            TenantRole::Superadmin,
        )
    }

    /// Explicitly bootstrap the initial owner account when the identity store is empty.
    /// Returns `Ok(true)` if a new owner account was created, `Ok(false)` if users already exist.
    pub fn bootstrap_owner_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
    ) -> Result<bool, String> {
        self.bootstrap_admin_if_empty(email, display_name, password, tenant_id, TenantRole::Owner)
    }

    /// Authenticate an existing user by email & password (strictly fail-closed).
    pub fn authenticate_user(
        &self,
        email: &str,
        password: &str,
        preferred_tenant: Option<&str>,
    ) -> Result<(UserRecord, String, TenantRole), String> {
        let clean_email = email.trim().to_ascii_lowercase();
        if clean_email.is_empty() || password.is_empty() {
            return Err("invalid email or password".into());
        }

        let (user, hash): (UserRecord, String) = {
            let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
            conn.query_row(
                "SELECT id, email, display_name, created_at_ms, password_hash
                 FROM host_users WHERE email = ?1",
                params![clean_email],
                |r| {
                    Ok((
                        UserRecord {
                            id: r.get(0)?,
                            email: r.get(1)?,
                            display_name: r.get(2)?,
                            created_at_ms: r.get(3)?,
                        },
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| format!("lookup user: {e}"))?
            .ok_or_else(|| "invalid email or password".to_string())?
        };

        if !verify_password(password, &hash) {
            return Err("invalid email or password".to_string());
        }

        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let membership: Option<(String, String)> = if let Some(tid) = preferred_tenant {
            conn.query_row(
                "SELECT tenant_id, role FROM host_memberships
                 WHERE user_id = ?1 AND tenant_id = ?2",
                params![user.id, tid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("lookup membership: {e}"))?
        } else {
            conn.query_row(
                "SELECT tenant_id, role FROM host_memberships
                 WHERE user_id = ?1 ORDER BY created_at_ms ASC LIMIT 1",
                params![user.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("lookup membership: {e}"))?
        };

        let (tenant_id, role_str) =
            membership.ok_or_else(|| "user does not belong to requested tenant".to_string())?;
        let role = TenantRole::parse(&role_str).unwrap_or(TenantRole::Member);
        Ok((user, tenant_id, role))
    }

    pub fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, email, display_name, created_at_ms FROM host_users ORDER BY created_at_ms ASC",
            )
            .map_err(|e| format!("prepare list_users: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UserRecord {
                    id: r.get(0)?,
                    email: r.get(1)?,
                    display_name: r.get(2)?,
                    created_at_ms: r.get(3)?,
                })
            })
            .map_err(|e| format!("query list_users: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read user row: {e}"))?);
        }
        Ok(out)
    }

    pub fn list_users_for_tenant(&self, tenant_id: &str) -> Result<Vec<UserRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT u.id, u.email, u.display_name, u.created_at_ms
                 FROM host_users u
                 INNER JOIN host_memberships m ON m.user_id = u.id
                 WHERE m.tenant_id = ?1
                 ORDER BY u.created_at_ms ASC",
            )
            .map_err(|e| format!("prepare list_users_for_tenant: {e}"))?;
        let rows = stmt
            .query_map(params![tenant_id], |r| {
                Ok(UserRecord {
                    id: r.get(0)?,
                    email: r.get(1)?,
                    display_name: r.get(2)?,
                    created_at_ms: r.get(3)?,
                })
            })
            .map_err(|e| format!("query list_users_for_tenant: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read tenant user row: {e}"))?);
        }
        Ok(out)
    }

    pub fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: TenantRole,
    ) -> Result<TenantMembershipRecord, String> {
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "INSERT INTO host_memberships (tenant_id, user_id, role, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(tenant_id, user_id) DO UPDATE SET role = excluded.role",
            params![tenant_id, user_id, role.as_str(), now],
        )
        .map_err(|e| format!("assign membership: {e}"))?;

        let email: String = conn
            .query_row(
                "SELECT email FROM host_users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .unwrap_or_default();

        Ok(TenantMembershipRecord {
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            email,
            role,
            created_at_ms: now,
        })
    }

    pub fn get_membership_role(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<TenantRole>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let role_str: Option<String> = conn
            .query_row(
                "SELECT role FROM host_memberships WHERE tenant_id = ?1 AND user_id = ?2",
                params![tenant_id, user_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| format!("lookup membership role: {e}"))?;
        Ok(role_str.map(|s| TenantRole::parse(&s).unwrap_or(TenantRole::Viewer)))
    }

    pub fn user_has_superadmin_role(&self, user_id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM host_memberships
                 WHERE user_id = ?1 AND lower(trim(role)) = 'superadmin'",
                params![user_id],
                |r| r.get(0),
            )
            .map_err(|e| format!("lookup superadmin role: {e}"))?;
        Ok(count > 0)
    }

    pub fn list_memberships(&self, tenant_id: &str) -> Result<Vec<TenantMembershipRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT m.tenant_id, m.user_id, u.email, m.role, m.created_at_ms
                 FROM host_memberships m
                 JOIN host_users u ON u.id = m.user_id
                 WHERE m.tenant_id = ?1
                 ORDER BY m.created_at_ms ASC",
            )
            .map_err(|e| format!("prepare list_memberships: {e}"))?;
        let rows = stmt
            .query_map(params![tenant_id], |r| {
                let role_str: String = r.get(3)?;
                Ok(TenantMembershipRecord {
                    tenant_id: r.get(0)?,
                    user_id: r.get(1)?,
                    email: r.get(2)?,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Viewer),
                    created_at_ms: r.get(4)?,
                })
            })
            .map_err(|e| format!("query list_memberships: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("read membership row: {e}"))?);
        }
        Ok(out)
    }

    pub fn mint_tenant_api_key(
        &self,
        tenant_id: &str,
        user_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, MintedApiKey), String> {
        let minted = mint_api_key();
        let id = format!("key-{}", random_hex_suffix());
        let now = now_ms();
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        conn.execute(
            "INSERT INTO host_api_keys (id, tenant_id, user_id, label, key_prefix, key_hash, role, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                id,
                tenant_id,
                user_id,
                label,
                minted.key_prefix,
                minted.key_hash,
                role.as_str(),
                now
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

    pub fn verify_api_key(&self, raw_key: &str) -> Option<VerifiedApiKey> {
        let conn = self.conn.lock().ok()?;
        let mut stmt = conn
            .prepare("SELECT id, tenant_id, user_id, label, key_hash, role FROM host_api_keys")
            .ok()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .ok()?;
        for row in rows.flatten() {
            let (id, tenant_id, user_id, label, hash, role_str) = row;
            if verify_api_key_hash(raw_key, &hash) {
                return Some(VerifiedApiKey {
                    id,
                    tenant_id,
                    user_id,
                    label,
                    role: TenantRole::parse(&role_str).unwrap_or(TenantRole::Member),
                });
            }
        }
        None
    }

    pub fn list_api_keys(&self, tenant_id: &str) -> Result<Vec<ApiKeySummary>, String> {
        let conn = self.conn.lock().map_err(|_| "identity db lock poisoned")?;
        let mut stmt = conn
            .prepare(
                "SELECT id, tenant_id, user_id, label, key_prefix, role, created_at_ms
                 FROM host_api_keys WHERE tenant_id = ?1 ORDER BY created_at_ms DESC",
            )
            .map_err(|e| format!("prepare list_api_keys: {e}"))?;
        let rows = stmt
            .query_map(params![tenant_id], |r| {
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
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_hex_suffix() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::getrandom(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manages_tenants_users_memberships_and_api_keys() {
        let store = TenantUserStore::open_in_memory().unwrap();
        let tenants = store.list_tenants().unwrap();
        assert_eq!(tenants.len(), 1);
        assert_eq!(tenants[0].id, "default");

        let acme = store.ensure_tenant("acme", "Acme Corp").unwrap();
        assert_eq!(acme.id, "acme");

        let (alice, mem) = store
            .create_user(
                "alice@acme.io",
                "Alice",
                "s3cret123",
                "acme",
                TenantRole::Admin,
            )
            .unwrap();
        assert_eq!(mem.role, TenantRole::Admin);

        let (authed, tid, role) = store
            .authenticate_user("alice@acme.io", "s3cret123", Some("acme"))
            .unwrap();
        assert_eq!(authed.id, alice.id);
        assert_eq!(tid, "acme");
        assert_eq!(role, TenantRole::Admin);
        assert!(store
            .authenticate_user("alice@acme.io", "wrong", Some("acme"))
            .is_err());

        let (summary, minted) = store
            .mint_tenant_api_key("acme", &alice.id, "ci-bot", TenantRole::Member)
            .unwrap();
        let verified = store.verify_api_key(&minted.plaintext_once).unwrap();
        assert_eq!(verified.id, summary.id);
        assert_eq!(verified.tenant_id, "acme");
        assert_eq!(verified.role, TenantRole::Member);
    }

    #[test]
    fn authenticate_fails_closed_on_empty_store_and_explicit_bootstrap_provisions_once() {
        let store = TenantUserStore::open_in_memory().unwrap();
        // Anonymous caller on an empty user table MUST fail closed (never auto-provision Owner).
        assert!(store
            .authenticate_user("attacker@evil.test", "pw123456", None)
            .is_err());
        assert!(store.list_users().unwrap().is_empty());

        // Explicit operator bootstrap creates initial Owner once and is idempotent thereafter.
        assert!(store
            .bootstrap_owner_if_empty("admin@local.test", "Admin", "Str0ngPass!", "default")
            .unwrap());
        assert!(!store
            .bootstrap_owner_if_empty("other@local.test", "Other", "Str0ngPass!", "default")
            .unwrap());
        let (_, tid, role) = store
            .authenticate_user("admin@local.test", "Str0ngPass!", None)
            .unwrap();
        assert_eq!(tid, "default");
        assert_eq!(role, TenantRole::Owner);
    }

    #[test]
    fn bootstrap_superadmin_and_api_key_roundtrip() {
        let store = TenantUserStore::open_in_memory().unwrap();
        assert!(store
            .bootstrap_superadmin_if_empty("root@cloud.test", "Root", "Str0ngPass!", "default")
            .unwrap());
        assert!(!store
            .bootstrap_superadmin_if_empty("root2@cloud.test", "Root2", "Str0ngPass!", "default")
            .unwrap());

        let (user, tid, role) = store
            .authenticate_user("root@cloud.test", "Str0ngPass!", None)
            .unwrap();
        assert_eq!(tid, "default");
        assert_eq!(role, TenantRole::Superadmin);

        let (_summary, minted) = store
            .mint_tenant_api_key("default", &user.id, "root-key", TenantRole::Superadmin)
            .unwrap();
        let verified = store.verify_api_key(&minted.plaintext_once).unwrap();
        assert_eq!(verified.role, TenantRole::Superadmin);
        assert_eq!(verified.tenant_id, "default");

        assert!(store.user_has_superadmin_role(&user.id).unwrap());
        assert_eq!(
            store.get_membership_role("default", &user.id).unwrap(),
            Some(TenantRole::Superadmin)
        );
        assert_eq!(store.get_membership_role("acme", &user.id).unwrap(), None);

        // Pure-whitespace passwords must fail closed.
        assert!(store
            .create_user(
                "spaces@cloud.test",
                "Spaces",
                "    ",
                "default",
                TenantRole::Member
            )
            .is_err());
        assert!(store
            .create_user(
                "short@cloud.test",
                "Short",
                "  ab  ",
                "default",
                TenantRole::Member
            )
            .is_err());
    }
}
