//! Multi-replica PostgreSQL encrypted secret adapter (`PgScopedSecretAdapter`)
//! and fail-closed shared vault master-key policy (`resolve_shared_vault_cipher`).

use agistack_runtime::{RuntimeError, RuntimeResult, ScopedSecretPort};
use agistack_storage_pg::PgSecretStore;
use agistack_vault_auth::SecretCipher;
use async_trait::async_trait;

const MAX_RECORD_KEY_LENGTH: usize = 512;

/// Resolve the shared AES-256-GCM vault cipher from `AGISTACK_VAULT_MASTER_KEY`
/// and `AGISTACK_REQUIRE_SHARED_VAULT`.
///
/// Fails closed if `AGISTACK_VAULT_MASTER_KEY` is present but malformed/all-zero,
/// or if `require_shared_vault` is true and no master key is configured.
pub fn resolve_shared_vault_cipher(
    require_shared_vault: bool,
    raw_master_key: Option<&str>,
) -> Result<Option<SecretCipher>, String> {
    if let Some(raw) = raw_master_key.map(str::trim).filter(|s| !s.is_empty()) {
        let cipher = SecretCipher::from_master_key_str(raw).map_err(|_| {
            "invalid AGISTACK_VAULT_MASTER_KEY: expected non-zero 32-byte key encoded as 64 hex chars or base64/base64url"
                .to_string()
        })?;
        return Ok(Some(cipher));
    }
    if require_shared_vault {
        return Err(
            "AGISTACK_VAULT_MASTER_KEY must be set when AGISTACK_REQUIRE_SHARED_VAULT=1"
                .to_string(),
        );
    }
    Ok(None)
}

/// Build the canonical AAD-bound scoped secret record key matching
/// [`agistack_vault_auth::ApplicationCredentialVault::put_scoped`].
pub(crate) fn build_scoped_secret_record_key(
    tenant_id: &str,
    plugin_id: &str,
    key: &str,
) -> RuntimeResult<String> {
    for seg in [tenant_id, plugin_id, key] {
        if seg.is_empty()
            || seg.contains(':')
            || seg.contains("..")
            || seg.contains('/')
            || seg.chars().any(char::is_control)
        {
            return Err(RuntimeError::Other(
                "application vault record key is invalid".into(),
            ));
        }
    }
    let full = format!("tenant:{tenant_id}:plugin:{plugin_id}:{key}");
    if full.len() > MAX_RECORD_KEY_LENGTH || full.chars().any(char::is_control) {
        return Err(RuntimeError::Other(
            "application vault record key is invalid".into(),
        ));
    }
    Ok(full)
}

/// Bridges PostgreSQL [`PgSecretStore`] + [`SecretCipher`] into [`ScopedSecretPort`]
/// with strict `(tenant_id, plugin_id, key)` AES-256-GCM AAD binding across replicas.
#[derive(Clone)]
pub struct PgScopedSecretAdapter {
    store: PgSecretStore,
    cipher: SecretCipher,
}

impl PgScopedSecretAdapter {
    pub fn new(store: PgSecretStore, cipher: SecretCipher) -> Self {
        Self { store, cipher }
    }

    pub fn key_fingerprint(&self) -> String {
        self.cipher.key_fingerprint()
    }
}

#[async_trait]
impl ScopedSecretPort for PgScopedSecretAdapter {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        let record_key = build_scoped_secret_record_key(tenant_id, plugin_id, key)?;
        let Some(ciphertext) = self
            .store
            .get(&record_key)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?
        else {
            return Ok(None);
        };
        let plaintext = self
            .cipher
            .decrypt(&record_key, &ciphertext)
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(Some(plaintext))
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        let record_key = build_scoped_secret_record_key(tenant_id, plugin_id, key)?;
        if value.is_empty() {
            return Err(RuntimeError::Other(
                "application vault record is invalid".into(),
            ));
        }
        let ciphertext = self
            .cipher
            .encrypt(&record_key, value)
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        self.store
            .put(&record_key, &ciphertext)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let record_key = build_scoped_secret_record_key(tenant_id, plugin_id, key)?;
        self.store
            .delete(&record_key)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn purge_plugin(&self, plugin_id: &str) -> RuntimeResult<u64> {
        let keys = self
            .store
            .list_keys_with_prefix("tenant:")
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        let mut removed = 0u64;
        for record_key in keys {
            // Format: tenant:{tenant_id}:plugin:{plugin_id}:{key}
            let mut parts = record_key.splitn(5, ':');
            if parts.next() == Some("tenant")
                && parts.next().is_some()
                && parts.next() == Some("plugin")
                && parts.next() == Some(plugin_id)
                && self
                    .store
                    .delete(&record_key)
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?
            {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_vault_policy_fails_closed_when_required_and_key_missing() {
        assert!(resolve_shared_vault_cipher(true, None).is_err());
        assert!(resolve_shared_vault_cipher(true, Some("   ")).is_err());
        assert!(resolve_shared_vault_cipher(false, Some("not-a-valid-key")).is_err());
        assert!(resolve_shared_vault_cipher(true, Some(&"00".repeat(32))).is_err());
        assert!(resolve_shared_vault_cipher(false, None).unwrap().is_none());

        let valid_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cipher = resolve_shared_vault_cipher(true, Some(valid_hex))
            .unwrap()
            .expect("valid 64-hex key must produce SecretCipher");
        assert_eq!(cipher.key_fingerprint().len(), 64);

        // Also accept base64-encoded 32-byte master key.
        let b64_key =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x42_u8; 32]);
        let cipher_b64 = resolve_shared_vault_cipher(true, Some(&b64_key))
            .unwrap()
            .expect("valid base64 key must produce SecretCipher");
        assert_eq!(cipher_b64.key_fingerprint().len(), 64);
    }

    #[test]
    fn scoped_secret_record_key_rejects_delimiter_and_traversal_escapes() {
        assert_eq!(
            build_scoped_secret_record_key("acme", "agistack.cloud-sandbox", "cubesandbox_api_key")
                .unwrap(),
            "tenant:acme:plugin:agistack.cloud-sandbox:cubesandbox_api_key"
        );
        assert!(build_scoped_secret_record_key("", "p", "k").is_err());
        assert!(build_scoped_secret_record_key("a:b", "p", "k").is_err());
        assert!(build_scoped_secret_record_key("a", "../p", "k").is_err());
        assert!(build_scoped_secret_record_key("a", "p", "k/x").is_err());
        assert!(build_scoped_secret_record_key("a", "p", "k\n").is_err());
    }
}
