use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

const FIRST: &str = "__host_cfg__.first";
const SECOND: &str = "__host_cfg__.second";

#[derive(Default)]
struct TestVault {
    entries: Mutex<BTreeMap<(String, String, String), String>>,
    fail_once: Mutex<Option<String>>,
}

#[async_trait]
impl ScopedSecretPort for TestVault {
    async fn get_secret(
        &self,
        tenant: &str,
        plugin: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(tenant.into(), plugin.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant: &str,
        plugin: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.entries
            .lock()
            .unwrap()
            .insert((tenant.into(), plugin.into(), key.into()), value.into());
        Ok(())
    }

    async fn delete_secret(&self, tenant: &str, plugin: &str, key: &str) -> RuntimeResult<bool> {
        let mut failure = self.fail_once.lock().unwrap();
        if failure.as_deref() == Some(key) {
            failure.take();
            return Err(RuntimeError::Other("injected".into()));
        }
        Ok(self
            .entries
            .lock()
            .unwrap()
            .remove(&(tenant.into(), plugin.into(), key.into()))
            .is_some())
    }
}

#[derive(Clone)]
struct SecretConnector;

impl PluginFactory for SecretConnector {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginFactory::manifest(&Connector::default());
        m.settings.defaults = json!({"first":"", "second":""});
        m.settings.schema = Some(json!({"type":"object", "properties":{
            "first":{"type":"string", "secret":true},
            "second":{"type":"string", "secret":true}
        }}));
        m
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(Self)
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for SecretConnector {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }

    async fn activate(&self, _: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

async fn boot(dir: &Path, vault: Arc<TestVault>) -> Arc<PluginManager> {
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(vault);
    let pm = PluginManager::new("desktop", dir, kernel, Arc::new(WasmtimePtcRuntime::new()));
    pm.register_native_plugin(Arc::new(SecretConnector));
    pm.bootstrap_all(&[]).await;
    pm
}

async fn prepare(dir: &Path, vault: &Arc<TestVault>) -> (Arc<PluginManager>, String) {
    let pm = boot(dir, vault.clone()).await;
    pm.insert_plugin_row_at_revision(PACKAGE, ROW, 0)
        .await
        .unwrap();
    pm.update_plugin_config(ROW, json!({"first":"one","second":"two"}))
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    let resource = vault
        .entries
        .lock()
        .unwrap()
        .keys()
        .find(|(_, _, k)| k == FIRST)
        .unwrap()
        .1
        .clone();
    assert!(resource.starts_with("_row_"));
    (pm, resource)
}

#[tokio::test]
async fn remove_row_purges_only_its_original_vault_resource() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(TestVault::default());
    let (pm, resource) = prepare(dir.path(), &vault).await;
    for (tenant, id) in [("default", PACKAGE), ("default", ROW), ("other", &resource)] {
        vault
            .set_secret(tenant, id, FIRST, "unrelated")
            .await
            .unwrap();
    }
    assert_eq!(pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap(), 4);
    let entries = vault.entries.lock().unwrap().clone();
    assert_eq!(entries.len(), 3);
    for (tenant, id) in [("default", PACKAGE), ("default", ROW), ("other", &resource)] {
        assert_eq!(
            vault
                .get_secret(tenant, id, FIRST)
                .await
                .unwrap()
                .as_deref(),
            Some("unrelated")
        );
    }
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn invalid_pending_undo_prevents_removal_before_unload() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(TestVault::default());
    let (pm, resource) = prepare(dir.path(), &vault).await;
    let undo = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    vault
        .set_secret("default", &resource, &undo, "invalid")
        .await
        .unwrap();
    assert_eq!(
        pm.remove_plugin_row_at_revision(ROW, 2).await.unwrap_err(),
        "plugin_manager/revision_conflict"
    );
    assert_eq!(
        pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap_err(),
        "CONFIG_RECOVERY_PENDING"
    );
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert_eq!(pm.patch_revision().unwrap(), 3);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn vault_delete_failure_restores_old_row_and_both_secret_fields() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(TestVault::default());
    let (pm, resource) = prepare(dir.path(), &vault).await;
    let patch = dir.path().join("profiles/desktop/profile.patch.yaml");
    let before = std::fs::read(&patch).unwrap();
    *vault.fail_once.lock().unwrap() = Some(SECOND.into());
    assert_eq!(
        pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap_err(),
        "CONFIG_VAULT_ERROR"
    );
    assert_eq!(std::fs::read(&patch).unwrap(), before);
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert_eq!(pm.patch_revision().unwrap(), 3);
    assert_eq!(
        vault
            .get_secret("default", &resource, FIRST)
            .await
            .unwrap()
            .as_deref(),
        Some("one")
    );
    assert_eq!(
        vault
            .get_secret("default", &resource, SECOND)
            .await
            .unwrap()
            .as_deref(),
        Some("two")
    );
    assert_eq!(pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap(), 4);
    assert!(vault.entries.lock().unwrap().is_empty());
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn restart_resolves_vault_undo_on_either_side_of_the_patch_commit() {
    for committed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(TestVault::default());
        let (pm, resource) = prepare(dir.path(), &vault).await;
        let patch = dir.path().join("profiles/desktop/profile.patch.yaml");
        let old = std::fs::read(&patch).unwrap();
        let marker = patch.with_extension("cleanup");
        *vault.fail_once.lock().unwrap() = Some("__host_cfg_remove".into());
        assert_eq!(
            pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap_err(),
            "CONFIG_RECOVERY_PENDING"
        );
        assert_eq!(std::fs::metadata(&marker).unwrap().len(), 0);
        assert_eq!(
            vault.get_secret("default", &resource, FIRST).await.unwrap(),
            None
        );
        pm.kernel().dispose().await;

        // An unrelated data directory with the same profile name cannot
        // consume this pending record, even with a forged empty hint.
        let other_dir = tempfile::tempdir().unwrap();
        let other_profile = other_dir.path().join("profiles/desktop");
        std::fs::create_dir_all(&other_profile).unwrap();
        std::fs::write(other_profile.join("profile.patch.cleanup"), []).unwrap();
        let other = boot(other_dir.path(), vault.clone()).await;
        assert!(other.runtime().plugin_registry().is_active(PACKAGE));
        other.kernel().dispose().await;
        assert_eq!(vault.entries.lock().unwrap().len(), 1);

        if !committed {
            // Simulate a crash immediately before atomic publication.
            std::fs::write(&patch, old).unwrap();
        }
        let restarted = boot(dir.path(), vault.clone()).await;
        assert!(!marker.exists());
        assert_eq!(
            restarted.runtime().plugin_registry().is_active(ROW),
            !committed
        );
        assert_eq!(
            restarted.patch_revision().unwrap(),
            if committed { 4 } else { 3 }
        );
        if committed {
            assert!(vault.entries.lock().unwrap().is_empty());
        } else {
            let raw = restarted
                .runtime()
                .settings()
                .get_raw(&format!("plugin:{ROW}"))
                .unwrap();
            assert_eq!(raw, json!({"first":"one", "second":"two"}));
            assert_eq!(vault.entries.lock().unwrap().len(), 2);
        }
        restarted.kernel().dispose().await;
    }
}

#[tokio::test]
async fn a_disk_marker_cannot_target_a_live_row_or_another_profile() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(TestVault::default());
    let (pm, resource) = prepare(dir.path(), &vault).await;
    let marker = dir.path().join("profiles/desktop/profile.patch.cleanup");
    std::fs::write(&marker, json!({"resource":resource,"row":ROW}).to_string()).unwrap();
    assert_eq!(
        pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap_err(),
        "CONFIG_RECOVERY_PENDING"
    );
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert_eq!(
        vault
            .get_secret("default", &resource, FIRST)
            .await
            .unwrap()
            .as_deref(),
        Some("one")
    );
    pm.kernel().dispose().await;
}

#[path = "mixed.rs"]
mod mixed;
