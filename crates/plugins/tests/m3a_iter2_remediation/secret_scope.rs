use super::*;

const ID: &str = "ext.scoped";
const NS: &str = "plugin:ext.scoped";

struct Scoped;

impl PluginFactory for Scoped {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = RejectingValidatorFactory(ID).manifest();
        manifest.schema_version = "2.1".into();
        manifest.multi_instance = true;
        manifest.settings.schema.as_mut().unwrap()["properties"]["fieldA"]["x-secret-scope"] =
            json!(["plainField"]);
        manifest
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(Self)
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Scoped {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }

    async fn activate(&self, _: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

fn manager(path: &Path, profile: &str, vault: &Arc<InMemorySecretPort>) -> Arc<PluginManager> {
    let kernel = HostKernel::new(profile);
    kernel.attach_secret_port(vault.clone());
    let pm = PluginManager::new(profile, path, kernel, Arc::new(WasmtimePtcRuntime::new()));
    pm.register_native_plugin(Arc::new(Scoped));
    pm
}

fn config(target: &str, value: &str) -> Value {
    json!({"fieldA":value, "fieldB":"", "plainField":target})
}

#[tokio::test]
async fn scoped_keys_follow_their_profile_on_restart_and_redacted_resave() {
    let root = tempfile::tempdir().unwrap();
    let vault = Arc::new(InMemorySecretPort::default());
    let profiles = [("desktop", "a", "first"), ("cloud", "b", "second")];
    for (profile, target, key) in profiles {
        let pm = manager(root.path(), profile, &vault);
        pm.update_plugin_config(ID, config(target, key))
            .await
            .unwrap();
        pm.kernel().dispose().await;
    }
    for (profile, target, key) in profiles {
        let pm = manager(root.path(), profile, &vault);
        let saved = pm.get_plugin_config(ID).await.unwrap();
        assert_eq!(saved["fieldA"], "[REDACTED]");
        pm.update_plugin_config(ID, saved).await.unwrap();
        pm.bootstrap_all(&[ID.into()]).await;
        assert_eq!(
            pm.runtime().settings().get_raw(NS),
            Some(config(target, key))
        );
        pm.update_plugin_config(ID, config(target, ""))
            .await
            .unwrap();
        pm.kernel().dispose().await;
    }
    assert!(vault.records.read().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_unbound_value_cannot_be_hydrated_or_preserved_as_a_scoped_key() {
    let root = tempfile::tempdir().unwrap();
    let vault = Arc::new(InMemorySecretPort::default());
    vault
        .set_secret("default", ID, "__host_cfg__.fieldA", "legacy")
        .await
        .unwrap();
    let pm = manager(root.path(), "desktop", &vault);
    pm.update_plugin_config(ID, config("init", "[REDACTED]"))
        .await
        .unwrap();
    pm.bootstrap_all(&[ID.into()]).await;
    assert_eq!(
        pm.runtime().settings().get_raw(NS),
        Some(config("init", ""))
    );
    pm.update_plugin_config(ID, config("init", "new"))
        .await
        .unwrap();
    assert!(vault
        .get_direct("default", ID, "__host_cfg__.fieldA")
        .is_none());
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn stale_profile_address_cannot_claim_a_scoped_key() {
    let root = tempfile::tempdir().unwrap();
    let vault = Arc::new(InMemorySecretPort::default());
    let pm = manager(root.path(), "desktop", &vault);
    pm.update_plugin_config(ID, config("first", "value"))
        .await
        .unwrap();
    pm.kernel().dispose().await;
    // Restoring an old profile file without its matching vault must fail closed.
    let patch = root.path().join("profiles/desktop/profile.patch.yaml");
    let raw = std::fs::read_to_string(&patch).unwrap();
    std::fs::write(patch, raw.replace("first", "second")).unwrap();
    let pm = manager(root.path(), "desktop", &vault);
    pm.bootstrap_all(&[ID.into()]).await;
    assert_eq!(
        pm.runtime().settings().get_raw(NS),
        Some(config("second", ""))
    );
    pm.update_plugin_config(ID, config("second", "[REDACTED]"))
        .await
        .unwrap();
    assert_eq!(
        pm.runtime().settings().get_raw(NS),
        Some(config("second", ""))
    );
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn removing_an_instance_purges_its_scoped_key() {
    let root = tempfile::tempdir().unwrap();
    let vault = Arc::new(InMemorySecretPort::default());
    let pm = manager(root.path(), "desktop", &vault);
    pm.bootstrap_all(&[]).await;
    let row = "ext.another";
    pm.insert_plugin_row_at_revision(ID, row, 0).await.unwrap();
    pm.update_plugin_config(row, config("target", "value"))
        .await
        .unwrap();
    assert_eq!(vault.records.read().unwrap().len(), 1);
    pm.remove_plugin_row_at_revision(row, 2).await.unwrap();
    assert!(vault.records.read().unwrap().is_empty());
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn interrupted_scoped_write_restores_the_bound_record_before_mount() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let vault = Arc::new(InMemorySecretPort::default());
    let pm = manager(root.path(), "desktop", &vault);
    let old = config("first", "initial");
    let previous = pm.update_plugin_config(ID, old.clone()).await.unwrap();
    pm.kernel().dispose().await;
    let ((_, _, key), value) = vault
        .records
        .read()
        .unwrap()
        .clone()
        .into_iter()
        .next()
        .unwrap();
    let undo = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    let journal = json!({"revision":previous.revision,"values":[[key, value]]});
    vault
        .set_secret("default", ID, &undo, &journal.to_string())
        .await
        .unwrap();
    vault
        .set_secret("default", ID, &key, "interrupted")
        .await
        .unwrap();
    let pm = manager(root.path(), "desktop", &vault);
    pm.bootstrap_all(&[ID.into()]).await;
    assert_eq!(pm.runtime().settings().get_raw(NS), Some(old));
    assert!(vault.get_direct("default", ID, &undo).is_none());
    pm.kernel().dispose().await;
}
