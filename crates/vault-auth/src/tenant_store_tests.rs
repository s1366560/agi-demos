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
