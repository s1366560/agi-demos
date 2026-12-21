use std::sync::Arc;

use agistack_runtime::{RuntimeError, RuntimeResult, ScopedSecretPort};
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;

/// Bridges `ApplicationCredentialVault` into `ScopedSecretPort` with strict
/// `(tenant_id, plugin_id, key)` AES-256-GCM AAD namespace isolation.
pub struct VaultScopedSecretAdapter {
    vault: Arc<ApplicationCredentialVault>,
}

impl VaultScopedSecretAdapter {
    pub fn new(vault: Arc<ApplicationCredentialVault>) -> Self {
        Self { vault }
    }
}

#[async_trait]
impl ScopedSecretPort for VaultScopedSecretAdapter {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        self.vault
            .get_scoped(tenant_id, plugin_id, key)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.vault
            .put_scoped(tenant_id, plugin_id, key, value)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        self.vault
            .clear_scoped(tenant_id, plugin_id, key)
            .map(|()| true)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn purge_plugin(&self, plugin_id: &str) -> RuntimeResult<u64> {
        let keys = self
            .vault
            .list_record_keys_with_prefix("tenant:")
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        let mut removed = 0u64;
        for record_key in keys {
            // Format: tenant:{tenant_id}:plugin:{plugin_id}:{key}
            let mut parts = record_key.splitn(5, ':');
            if parts.next() == Some("tenant")
                && parts.next().is_some()
                && parts.next() == Some("plugin")
                && parts.next() == Some(plugin_id)
            {
                self.vault
                    .clear(&record_key)
                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Boot-only provider reader, restricted to the legacy router namespace.
/// The runtime obtains its own revocable ScopedHostApi during activation.
#[cfg(test)]
pub struct BootProviderKeys<'a>(pub Option<&'a ApplicationCredentialVault>);

#[cfg(test)]
#[async_trait]
impl agistack_llm_router::llm_secrets::ProviderKeys for BootProviderKeys<'_> {
    async fn provider_key(&self, key: &str) -> Option<String> {
        use agistack_llm_router::{llm_secrets::LLM_SECRET_TENANT, LLM_PLUGIN_ID};
        if !key.starts_with("provider.") || !key.ends_with(".api_key") {
            return None;
        }
        self.0?
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, key)
            .ok()
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scoped_vault_reopens_with_tenant_and_plugin_isolation() {
        let data = tempfile::tempdir().unwrap();
        let open = || {
            VaultScopedSecretAdapter::new(Arc::new(
                ApplicationCredentialVault::open(data.path()).unwrap(),
            ))
        };
        let marker = uuid::Uuid::new_v4().to_string();
        open()
            .set_secret("tenant-a", "plugin.x", "entry", &marker)
            .await
            .unwrap();
        let reopened = open();
        for (tenant, plugin) in [("tenant-b", "plugin.x"), ("tenant-a", "plugin.y")] {
            assert!(reopened
                .get_secret(tenant, plugin, "entry")
                .await
                .unwrap()
                .is_none());
        }
        let restored = reopened
            .get_secret("tenant-a", "plugin.x", "entry")
            .await
            .unwrap();
        assert!(restored.as_ref() == Some(&marker));
        reopened
            .delete_secret("tenant-a", "plugin.x", "entry")
            .await
            .unwrap();
        assert!(reopened
            .get_secret("tenant-a", "plugin.x", "entry")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn host_configuration_and_plugin_keys_remain_distinct_in_the_real_vault() {
        use agistack_runtime::{
            HostKernel, PluginManifestV2, PluginRuntimeKind, ScopedHostApi, ZeroPrivilegePlugin,
        };

        const ID: &str = "test.probe";
        const KEY: &str = "__host_cfg__.field";

        struct Probe;
        #[async_trait]
        impl ZeroPrivilegePlugin for Probe {
            fn manifest(&self) -> PluginManifestV2 {
                let mut m =
                    PluginManifestV2::new(ID, "Probe", "1.0.0", PluginRuntimeKind::NativeModule);
                m.permissions.required.push("secret:self".into());
                m
            }

            async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
                // Vault keys and their AAD are byte-exact. Case, spaces, and
                // prefixes in a different position are significant.
                for key in [
                    "provider.openai.api_key",
                    "__HOST_CFG__.field",
                    " __host_cfg__.field",
                    "user.__host_cfg__.field",
                ] {
                    assert!(host.secret_get("default", key).await?.is_none());
                    let marker = uuid::Uuid::new_v4().to_string();
                    host.secret_set("default", key, &marker).await?;
                    assert!(host.secret_get("default", key).await?.as_ref() == Some(&marker));
                    host.secret_delete("default", key).await?;
                    assert!(host.secret_get("default", key).await?.is_none());
                }
                assert!(matches!(
                    host.secret_get("default", KEY).await,
                    Err(RuntimeError::PermissionDenied { .. })
                ));
                assert!(matches!(
                    host.secret_set("default", KEY, "attempt").await,
                    Err(RuntimeError::PermissionDenied { .. })
                ));
                assert!(matches!(
                    host.secret_delete("default", KEY).await,
                    Err(RuntimeError::PermissionDenied { .. })
                ));
                Ok(())
            }
        }

        let data = tempfile::tempdir().unwrap();
        let kernel = HostKernel::new("desktop");
        let vault = ApplicationCredentialVault::open(data.path()).unwrap();
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::new(vault))));
        let marker = uuid::Uuid::new_v4().to_string();
        kernel
            .set_plugin_secret("default", ID, KEY, &marker)
            .await
            .unwrap();
        kernel
            .mount_plugin(Arc::new(Probe), None, None)
            .await
            .unwrap();
        assert!(
            kernel
                .get_plugin_secret("default", ID, KEY)
                .await
                .unwrap()
                .as_ref()
                == Some(&marker)
        );
        kernel
            .delete_plugin_secret("default", ID, KEY)
            .await
            .unwrap();
        assert!(kernel
            .get_plugin_secret("default", ID, KEY)
            .await
            .unwrap()
            .is_none());
        kernel.dispose().await;
    }
}
