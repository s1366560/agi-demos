use super::*;
use crate::secrets::DEVICE_TOKEN_PREFIX;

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
    assert!(store.verify_device_token(&minted.plaintext_once).is_none());

    // Revoking API key immediately invalidates verification and hides from list.
    assert!(store.revoke_api_key("acme", &summary.id, None).unwrap());
    assert!(store.verify_api_key(&minted.plaintext_once).is_none());
    assert!(store.list_api_keys("acme").unwrap().is_empty());
}

#[test]
fn authenticate_fails_closed_on_empty_store_and_explicit_bootstrap_provisions_once() {
    let store = TenantUserStore::open_in_memory().unwrap();
    assert!(store
        .authenticate_user("attacker@evil.test", "pw123456", None)
        .is_err());
    assert!(store.list_users().unwrap().is_empty());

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

#[test]
fn mint_device_token_rotates_isolates_and_revokes() {
    let store = TenantUserStore::open_in_memory().unwrap();
    let (user, _) = store
        .create_user("dev@acme.io", "Dev", "pass1234", "acme", TenantRole::Member)
        .unwrap();

    let (s1, m1) = store
        .mint_device_token("acme", &user.id, "dev-mac-1", "MacBook", TenantRole::Member)
        .unwrap();
    assert!(m1.plaintext_once.starts_with(DEVICE_TOKEN_PREFIX));
    assert_eq!(m1.plaintext_once.len(), DEVICE_TOKEN_PREFIX.len() + 64);
    assert!(m1.plaintext_once[DEVICE_TOKEN_PREFIX.len()..]
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

    // Prefix/kind isolation: verifies as device token, NOT as API key.
    let v1 = store.verify_device_token(&m1.plaintext_once).unwrap();
    assert_eq!(v1.id, s1.id);
    assert_eq!(v1.device_id.as_deref(), Some("dev-mac-1"));
    assert!(store.verify_api_key(&m1.plaintext_once).is_none());
    assert!(store.list_api_keys("acme").unwrap().is_empty());

    // Minting again for the same device rotates (revokes) the prior token automatically.
    let (_s2, m2) = store
        .mint_device_token("acme", &user.id, "dev-mac-1", "MacBook", TenantRole::Member)
        .unwrap();
    assert!(store.verify_device_token(&m1.plaintext_once).is_none());
    assert!(store.verify_device_token(&m2.plaintext_once).is_some());
    assert_eq!(
        store
            .list_device_tokens_for_user("acme", &user.id)
            .unwrap()
            .len(),
        1
    );

    // Revoking by device_id immediately invalidates token.
    let revoked_count = store
        .revoke_device_tokens("acme", &user.id, "dev-mac-1")
        .unwrap();
    assert_eq!(revoked_count, 1);
    assert!(store.verify_device_token(&m2.plaintext_once).is_none());
}

#[test]
fn legacy_host_api_keys_schema_migrates_cleanly_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy-identity.db");

    // Seed a pre-M1B database lacking token_kind/device_id/revoked_at_ms/expires_at_ms.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE host_tenants (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
             CREATE TABLE host_users (id TEXT PRIMARY KEY NOT NULL, email TEXT UNIQUE NOT NULL, display_name TEXT NOT NULL, password_hash TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
             CREATE TABLE host_memberships (tenant_id TEXT NOT NULL, user_id TEXT NOT NULL, role TEXT NOT NULL, created_at_ms INTEGER NOT NULL, PRIMARY KEY (tenant_id, user_id));
             CREATE TABLE host_api_keys (id TEXT PRIMARY KEY NOT NULL, tenant_id TEXT NOT NULL, user_id TEXT NOT NULL, label TEXT NOT NULL, key_prefix TEXT NOT NULL, key_hash TEXT NOT NULL, role TEXT NOT NULL, created_at_ms INTEGER NOT NULL);",
        )
        .unwrap();
        let legacy_key = crate::auth::mint_api_key();
        conn.execute(
            "INSERT INTO host_api_keys (id, tenant_id, user_id, label, key_prefix, key_hash, role, created_at_ms)
             VALUES ('key-legacy', 'default', 'usr-1', 'old', ?1, ?2, 'member', 100)",
            params![legacy_key.key_prefix, legacy_key.key_hash],
        )
        .unwrap();
        std::fs::write(dir.path().join("legacy_key.txt"), legacy_key.plaintext_once).unwrap();
    }

    let store = TenantUserStore::open_file(&db_path).unwrap();
    let raw_legacy = std::fs::read_to_string(dir.path().join("legacy_key.txt")).unwrap();
    let verified = store.verify_api_key(&raw_legacy).unwrap();
    assert_eq!(verified.id, "key-legacy");
    assert_eq!(verified.token_kind, "api_key");

    let (_sum, dev_tok) = store
        .mint_device_token("default", "usr-1", "dev-1", "Laptop", TenantRole::Member)
        .unwrap();
    assert!(store.verify_device_token(&dev_tok.plaintext_once).is_some());
}

#[test]
fn revoke_api_key_and_revoke_device_token_enforce_strict_token_kind_isolation() {
    let store = TenantUserStore::open_in_memory().unwrap();
    let (user, _) = store
        .create_user(
            "exadmin@acme.io",
            "ExAdmin",
            "pass1234",
            "acme",
            TenantRole::Admin,
        )
        .unwrap();

    let (api_sum, api_minted) = store
        .mint_tenant_api_key("acme", &user.id, "tenant-key", TenantRole::Admin)
        .unwrap();
    let (dev_sum, dev_minted) = store
        .mint_device_token("acme", &user.id, "dev-1", "Laptop", TenantRole::Member)
        .unwrap();

    // revoke_device_token must NOT revoke an api_key (even for the same owning user).
    assert!(!store
        .revoke_device_token("acme", &api_sum.id, Some(&user.id))
        .unwrap());
    assert!(!store
        .revoke_device_token("acme", &api_sum.id, None)
        .unwrap());
    assert!(store.verify_api_key(&api_minted.plaintext_once).is_some());

    // revoke_api_key must NOT revoke a device_token.
    assert!(!store
        .revoke_api_key("acme", &dev_sum.id, Some(&user.id))
        .unwrap());
    assert!(!store.revoke_api_key("acme", &dev_sum.id, None).unwrap());
    assert!(store
        .verify_device_token(&dev_minted.plaintext_once)
        .is_some());

    // Matching kind revocation succeeds cleanly and immediately invalidates the secret.
    assert!(store
        .revoke_device_token("acme", &dev_sum.id, Some(&user.id))
        .unwrap());
    assert!(store
        .verify_device_token(&dev_minted.plaintext_once)
        .is_none());
    assert!(store.verify_api_key(&api_minted.plaintext_once).is_some());

    assert!(store.revoke_api_key("acme", &api_sum.id, None).unwrap());
    assert!(store.verify_api_key(&api_minted.plaintext_once).is_none());
}

struct MockKeyEntry {
    summary: ApiKeySummary,
    raw_secret: String,
    token_kind: String,
    device_id: Option<String>,
    revoked: bool,
}

#[derive(Default)]
struct MockIdentityBackend {
    calls: Mutex<Vec<String>>,
    tenants: Mutex<Vec<TenantRecord>>,
    users: Mutex<Vec<(UserRecord, String)>>,
    memberships: Mutex<Vec<TenantMembershipRecord>>,
    keys: Mutex<Vec<MockKeyEntry>>,
}

impl MockIdentityBackend {
    fn record(&self, op: &str) {
        self.calls.lock().unwrap().push(op.to_string());
    }

    fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn verify_by_kind(&self, kind: &str, raw: &str) -> Option<VerifiedApiKey> {
        self.keys
            .lock()
            .unwrap()
            .iter()
            .find(|e| !e.revoked && e.token_kind == kind && e.raw_secret == raw)
            .map(|e| VerifiedApiKey {
                id: e.summary.id.clone(),
                tenant_id: e.summary.tenant_id.clone(),
                user_id: e.summary.user_id.clone(),
                role: e.summary.role,
                label: e.summary.label.clone(),
                token_kind: e.token_kind.clone(),
                device_id: e.device_id.clone(),
            })
    }

    fn revoke_by_kind(
        &self,
        kind: &str,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> bool {
        let mut keys = self.keys.lock().unwrap();
        for entry in keys.iter_mut() {
            if !entry.revoked
                && entry.token_kind == kind
                && entry.summary.tenant_id == tenant_id
                && entry.summary.id == key_id
                && caller_user_id.is_none_or(|uid| entry.summary.user_id == uid)
            {
                entry.revoked = true;
                return true;
            }
        }
        false
    }
}

impl crate::IdentityBackend for MockIdentityBackend {
    fn ensure_tenant(&self, id: &str, name: &str) -> Result<TenantRecord, String> {
        self.record("ensure_tenant");
        let mut tenants = self.tenants.lock().unwrap();
        if let Some(existing) = tenants.iter().find(|t| t.id == id) {
            return Ok(existing.clone());
        }
        let rec = TenantRecord {
            id: id.to_string(),
            name: name.to_string(),
            created_at_ms: 100,
        };
        tenants.push(rec.clone());
        Ok(rec)
    }

    fn list_tenants(&self) -> Result<Vec<TenantRecord>, String> {
        self.record("list_tenants");
        Ok(self.tenants.lock().unwrap().clone())
    }

    fn create_user(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<(UserRecord, TenantMembershipRecord), String> {
        self.record("create_user");
        let user = UserRecord {
            id: format!("mock-usr-{}", self.users.lock().unwrap().len() + 1),
            email: email.to_string(),
            display_name: display_name.to_string(),
            created_at_ms: 200,
        };
        let membership = TenantMembershipRecord {
            tenant_id: tenant_id.to_string(),
            user_id: user.id.clone(),
            email: email.to_string(),
            role,
            created_at_ms: 200,
        };
        self.users
            .lock()
            .unwrap()
            .push((user.clone(), password.to_string()));
        self.memberships.lock().unwrap().push(membership.clone());
        Ok((user, membership))
    }

    fn bootstrap_admin_if_empty(
        &self,
        email: &str,
        display_name: &str,
        password: &str,
        tenant_id: &str,
        role: TenantRole,
    ) -> Result<bool, String> {
        self.record("bootstrap_admin_if_empty");
        if !self.users.lock().unwrap().is_empty() {
            return Ok(false);
        }
        let _ = self.create_user(email, display_name, password, tenant_id, role)?;
        Ok(true)
    }

    fn authenticate_user(
        &self,
        email: &str,
        password: &str,
        preferred_tenant: Option<&str>,
    ) -> Result<(UserRecord, String, TenantRole), String> {
        self.record("authenticate_user");
        let users = self.users.lock().unwrap();
        let (user, stored_pw) = users
            .iter()
            .find(|(u, _)| u.email == email)
            .ok_or_else(|| "invalid email or password".to_string())?;
        if stored_pw != password {
            return Err("invalid email or password".to_string());
        }
        let memberships = self.memberships.lock().unwrap();
        let mem = memberships
            .iter()
            .find(|m| m.user_id == user.id && preferred_tenant.is_none_or(|tid| m.tenant_id == tid))
            .ok_or_else(|| "user does not belong to requested tenant".to_string())?;
        Ok((user.clone(), mem.tenant_id.clone(), mem.role))
    }

    fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        self.record("list_users");
        Ok(self
            .users
            .lock()
            .unwrap()
            .iter()
            .map(|(u, _)| u.clone())
            .collect())
    }

    fn list_users_for_tenant(&self, tenant_id: &str) -> Result<Vec<UserRecord>, String> {
        self.record("list_users_for_tenant");
        let member_ids: HashSet<String> = self
            .memberships
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.tenant_id == tenant_id)
            .map(|m| m.user_id.clone())
            .collect();
        Ok(self
            .users
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _)| member_ids.contains(&u.id))
            .map(|(u, _)| u.clone())
            .collect())
    }

    fn assign_membership(
        &self,
        tenant_id: &str,
        user_id: &str,
        role: TenantRole,
    ) -> Result<TenantMembershipRecord, String> {
        self.record("assign_membership");
        let rec = TenantMembershipRecord {
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            email: "assigned@mock.test".to_string(),
            role,
            created_at_ms: 300,
        };
        self.memberships.lock().unwrap().push(rec.clone());
        Ok(rec)
    }

    fn get_membership_role(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Option<TenantRole>, String> {
        self.record("get_membership_role");
        Ok(self
            .memberships
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|m| m.tenant_id == tenant_id && m.user_id == user_id)
            .map(|m| m.role))
    }

    fn user_has_superadmin_role(&self, user_id: &str) -> Result<bool, String> {
        self.record("user_has_superadmin_role");
        Ok(self
            .memberships
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.user_id == user_id && m.role == TenantRole::Superadmin))
    }

    fn list_memberships(&self, tenant_id: &str) -> Result<Vec<TenantMembershipRecord>, String> {
        self.record("list_memberships");
        Ok(self
            .memberships
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.tenant_id == tenant_id)
            .cloned()
            .collect())
    }

    fn mint_tenant_api_key(
        &self,
        tenant_id: &str,
        user_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, crate::MintedApiKey), String> {
        self.record("mint_tenant_api_key");
        let minted = crate::auth::mint_api_key();
        let summary = ApiKeySummary {
            id: format!("mock-key-{}", self.keys.lock().unwrap().len() + 1),
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            label: label.to_string(),
            key_prefix: minted.key_prefix.clone(),
            role,
            created_at_ms: 400,
        };
        self.keys.lock().unwrap().push(MockKeyEntry {
            summary: summary.clone(),
            raw_secret: minted.plaintext_once.clone(),
            token_kind: "api_key".to_string(),
            device_id: None,
            revoked: false,
        });
        Ok((summary, minted))
    }

    fn mint_device_token(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
        label: &str,
        role: TenantRole,
    ) -> Result<(ApiKeySummary, crate::MintedApiKey), String> {
        self.record("mint_device_token");
        let minted = crate::auth::mint_device_token();
        let summary = ApiKeySummary {
            id: format!("mock-dev-{}", self.keys.lock().unwrap().len() + 1),
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            label: label.to_string(),
            key_prefix: minted.key_prefix.clone(),
            role,
            created_at_ms: 500,
        };
        self.keys.lock().unwrap().push(MockKeyEntry {
            summary: summary.clone(),
            raw_secret: minted.plaintext_once.clone(),
            token_kind: "device_token".to_string(),
            device_id: Some(device_id.to_string()),
            revoked: false,
        });
        Ok((summary, minted))
    }

    fn verify_api_key(&self, raw_key: &str) -> Option<VerifiedApiKey> {
        self.record("verify_api_key");
        self.verify_by_kind("api_key", raw_key)
    }

    fn verify_device_token(&self, raw_token: &str) -> Option<VerifiedApiKey> {
        self.record("verify_device_token");
        self.verify_by_kind("device_token", raw_token)
    }

    fn revoke_api_key(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        self.record("revoke_api_key");
        Ok(self.revoke_by_kind("api_key", tenant_id, key_id, caller_user_id))
    }

    fn revoke_device_token(
        &self,
        tenant_id: &str,
        key_id: &str,
        caller_user_id: Option<&str>,
    ) -> Result<bool, String> {
        self.record("revoke_device_token");
        Ok(self.revoke_by_kind("device_token", tenant_id, key_id, caller_user_id))
    }

    fn revoke_device_tokens(
        &self,
        tenant_id: &str,
        user_id: &str,
        device_id: &str,
    ) -> Result<usize, String> {
        self.record("revoke_device_tokens");
        let mut keys = self.keys.lock().unwrap();
        let mut count = 0;
        for entry in keys.iter_mut() {
            if !entry.revoked
                && entry.token_kind == "device_token"
                && entry.summary.tenant_id == tenant_id
                && entry.summary.user_id == user_id
                && entry.device_id.as_deref() == Some(device_id)
            {
                entry.revoked = true;
                count += 1;
            }
        }
        Ok(count)
    }

    fn list_api_keys(&self, tenant_id: &str) -> Result<Vec<ApiKeySummary>, String> {
        self.record("list_api_keys");
        Ok(self
            .keys
            .lock()
            .unwrap()
            .iter()
            .filter(|e| !e.revoked && e.token_kind == "api_key" && e.summary.tenant_id == tenant_id)
            .map(|e| e.summary.clone())
            .collect())
    }

    fn list_device_tokens_for_user(
        &self,
        tenant_id: &str,
        user_id: &str,
    ) -> Result<Vec<ApiKeySummary>, String> {
        self.record("list_device_tokens_for_user");
        Ok(self
            .keys
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                !e.revoked
                    && e.token_kind == "device_token"
                    && e.summary.tenant_id == tenant_id
                    && e.summary.user_id == user_id
            })
            .map(|e| e.summary.clone())
            .collect())
    }

    fn notification_preferences(
        &self,
        _profile: &str,
        _tenant_id: &str,
        _user_id: &str,
    ) -> Result<Vec<crate::notification_preferences::NotificationPreference>, String> {
        self.record("notification_preferences");
        Ok(Vec::new())
    }

    fn set_notification_preference(
        &self,
        _profile: &str,
        _tenant_id: &str,
        _user_id: &str,
        _plugin_id: &str,
        _enabled: bool,
        expected_revision: u32,
    ) -> Result<bool, String> {
        self.record("set_notification_preference");
        Ok(expected_revision == 0)
    }
}

#[test]
fn tenant_user_store_with_backend_delegates_all_identity_and_key_operations() {
    let backend = Arc::new(MockIdentityBackend::default());
    let store = TenantUserStore::with_backend(backend.clone());

    let tenant = store.ensure_tenant("cloud-t1", "Cloud Tenant 1").unwrap();
    assert_eq!(tenant.id, "cloud-t1");
    assert_eq!(store.list_tenants().unwrap().len(), 1);

    assert!(store
        .bootstrap_superadmin_if_empty("root@cloud.io", "Root", "pass1234", "cloud-t1")
        .unwrap());
    assert!(!store
        .bootstrap_owner_if_empty("owner@cloud.io", "Owner", "pass1234", "cloud-t1")
        .unwrap());

    let (alice, mem) = store
        .create_user(
            "alice@cloud.io",
            "Alice",
            "pass1234",
            "cloud-t1",
            TenantRole::Admin,
        )
        .unwrap();
    assert_eq!(mem.role, TenantRole::Admin);

    let (authed, tid, role) = store
        .authenticate_user("alice@cloud.io", "pass1234", Some("cloud-t1"))
        .unwrap();
    assert_eq!(authed.id, alice.id);
    assert_eq!(tid, "cloud-t1");
    assert_eq!(role, TenantRole::Admin);

    assert_eq!(store.list_users().unwrap().len(), 2);
    assert_eq!(store.list_users_for_tenant("cloud-t1").unwrap().len(), 2);
    let assigned = store
        .assign_membership("cloud-t1", &alice.id, TenantRole::Owner)
        .unwrap();
    assert_eq!(assigned.role, TenantRole::Owner);
    assert_eq!(
        store.get_membership_role("cloud-t1", &alice.id).unwrap(),
        Some(TenantRole::Owner)
    );
    assert!(!store.user_has_superadmin_role(&alice.id).unwrap());
    assert!(!store.list_memberships("cloud-t1").unwrap().is_empty());

    let (api_sum, api_minted) = store
        .mint_tenant_api_key("cloud-t1", &alice.id, "ci", TenantRole::Admin)
        .unwrap();
    let verified_api = store.verify_api_key(&api_minted.plaintext_once).unwrap();
    assert_eq!(verified_api.id, api_sum.id);
    assert_eq!(store.list_api_keys("cloud-t1").unwrap().len(), 1);
    assert!(store
        .revoke_api_key("cloud-t1", &api_sum.id, Some(&alice.id))
        .unwrap());
    assert!(store.verify_api_key(&api_minted.plaintext_once).is_none());

    let (dev_sum, dev_minted) = store
        .mint_device_token(
            "cloud-t1",
            &alice.id,
            "dev-edge-1",
            "Edge",
            TenantRole::Member,
        )
        .unwrap();
    let verified_dev = store
        .verify_device_token(&dev_minted.plaintext_once)
        .unwrap();
    assert_eq!(verified_dev.id, dev_sum.id);
    assert_eq!(verified_dev.device_id.as_deref(), Some("dev-edge-1"));
    assert_eq!(
        store
            .list_device_tokens_for_user("cloud-t1", &alice.id)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .revoke_device_tokens("cloud-t1", &alice.id, "dev-edge-1")
            .unwrap(),
        1
    );
    assert!(store
        .verify_device_token(&dev_minted.plaintext_once)
        .is_none());

    let (dev2_sum, dev2_minted) = store
        .mint_device_token(
            "cloud-t1",
            &alice.id,
            "dev-edge-2",
            "Edge2",
            TenantRole::Member,
        )
        .unwrap();
    assert!(store
        .revoke_device_token("cloud-t1", &dev2_sum.id, Some(&alice.id))
        .unwrap());
    assert!(store
        .verify_device_token(&dev2_minted.plaintext_once)
        .is_none());

    let calls = backend.recorded_calls();
    for expected in [
        "ensure_tenant",
        "list_tenants",
        "bootstrap_admin_if_empty",
        "create_user",
        "authenticate_user",
        "list_users",
        "list_users_for_tenant",
        "assign_membership",
        "get_membership_role",
        "user_has_superadmin_role",
        "list_memberships",
        "mint_tenant_api_key",
        "verify_api_key",
        "list_api_keys",
        "revoke_api_key",
        "mint_device_token",
        "verify_device_token",
        "list_device_tokens_for_user",
        "revoke_device_tokens",
        "revoke_device_token",
    ] {
        assert!(
            calls.iter().any(|c| c == expected),
            "expected backend call '{expected}' to be recorded; got {calls:?}"
        );
    }
}
