use super::*;

#[tokio::test]
async fn replacement_manifest_cannot_reclassify_mounted_secrets_before_remount() {
    const ID: &str = "ext.swapped";
    struct Replacement;
    impl PluginFactory for Replacement {
        fn manifest(&self) -> PluginManifestV2 {
            let mut manifest = RejectingValidatorFactory(ID).manifest();
            manifest.settings.schema.as_mut().unwrap()["properties"]["fieldA"] =
                json!({"type":"string"});
            manifest.settings.patch_fields = Some(vec!["plainField".into(), "fieldA".into()]);
            manifest
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            unreachable!("the replacement has not been mounted")
        }
    }

    let root = make_temp_dir("m3a-replacement");
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(InMemorySecretPort::default()));
    let pm = PluginManager::new(
        "desktop",
        &root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(ID)));
    pm.bootstrap_all(&[ID.into()]).await;
    let original = json!({"fieldA":"old", "fieldB":"", "plainField":"original"});
    let saved = pm.update_plugin_config(ID, original.clone()).await.unwrap();
    let profile = pm.patch_revision().unwrap();
    pm.register_native_plugin(Arc::new(Replacement));

    // Redacting the current cell using the new factory would return fieldA in clear.
    for field in ["plainField", "fieldA"] {
        let result = pm
            .patch_plugin_config(
                ID,
                serde_json::Map::from_iter([(field.into(), json!("changed"))]),
                saved.revision,
                Some(profile),
            )
            .await;
        assert_eq!(result.err().as_deref(), Some("CONFIG_CONFLICT"));
    }
    let result = pm.update_plugin_config(ID, original.clone()).await;
    assert_eq!(result.err().as_deref(), Some("CONFIG_CONFLICT"));
    assert_eq!(pm.patch_revision().unwrap(), profile);
    assert_eq!(
        kernel.context().settings().get_raw("plugin:ext.swapped"),
        Some(original)
    );
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn config_write_failure_preserves_last_live_value_and_vault() {
    let root = make_temp_dir("m3a-save-fault");
    let secrets = Arc::new(InMemorySecretPort::default());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(secrets.clone());
    let pm = PluginManager::new(
        "desktop",
        &root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let plugin = "ext.reqsec";
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(plugin)));
    pm.bootstrap_all(&[plugin.to_string()]).await;
    let old = json!({"fieldA":"old", "fieldB":"", "plainField":"old"});
    pm.update_plugin_config(plugin, old.clone()).await.unwrap();

    // Replace the destination with a directory in this disposable profile.
    let path = root.join("profiles/desktop/profile.patch.yaml");
    std::fs::rename(&path, root.join("old.yaml")).unwrap();
    std::fs::create_dir(&path).unwrap();
    let new = json!({"fieldA":"new", "fieldB":"added", "plainField":"new"});
    assert!(pm.update_plugin_config(plugin, new).await.is_err());
    assert_eq!(
        kernel.context().settings().get_raw("plugin:ext.reqsec"),
        Some(old)
    );
    assert_eq!(
        secrets
            .get_direct("default", plugin, "__host_cfg__.fieldA")
            .as_deref(),
        Some("old")
    );
    assert_eq!(
        secrets.get_direct("default", plugin, "__host_cfg__.fieldB"),
        None
    );
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn configuration_revision_prevents_races_and_survives_restart() {
    let root = make_temp_dir("m3a-cas");
    let secrets = Arc::new(InMemorySecretPort::default());
    let plugin = "ext.reqsec";
    let current;
    {
        let kernel = HostKernel::new("desktop");
        kernel.attach_secret_port(secrets.clone());
        let pm = PluginManager::new(
            "desktop",
            &root,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(RejectingValidatorFactory(plugin)));
        pm.bootstrap_all(&[plugin.to_string()]).await;
        let before = pm.get_plugin_config_versioned(plugin).await.unwrap();
        assert!(before.applied);
        let save = |label| {
            pm.update_plugin_config_checked(
                plugin,
                json!({"fieldA":label, "fieldB":"", "plainField":label}),
                Some(before.revision),
            )
        };
        let (a, b) = tokio::join!(save("first"), save("second"));
        assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
        let (winner, loser) = if a.is_ok() { (a, b) } else { (b, a) };
        current = winner.unwrap();
        assert_eq!(loser.unwrap_err(), "CONFIG_CONFLICT");
        assert_eq!(current.revision, before.revision + 1);
        assert_eq!(
            secrets
                .get_direct("default", plugin, "__host_cfg__.fieldA")
                .as_deref(),
            current.config["plainField"].as_str()
        );
        let assembled = pm.ui_assembly().await;
        let row = assembled
            .settings_sections
            .iter()
            .find(|s| s.plugin_id == plugin)
            .unwrap();
        assert_eq!(row.revision, current.revision);
        assert_eq!(row.value, current.config);
        kernel.dispose().await;
    }
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(secrets.clone());
    let pm = PluginManager::new(
        "desktop",
        &root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(plugin)));
    pm.bootstrap_all(&[plugin.to_string()]).await;
    assert_eq!(
        pm.get_plugin_config_versioned(plugin).await.unwrap(),
        current
    );
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn interrupted_secret_save_is_compensated_before_next_mount() {
    use sha2::{Digest, Sha256};
    let root = make_temp_dir("m3a-restart");
    let secrets = Arc::new(InMemorySecretPort::default());
    let plugin = "ext.reqsec";
    // Simulate a crash after the first Vault mutation, before patch publication.
    let record = json!({"revision":1,"values":[["__host_cfg__.fieldA", "old"],["__host_cfg__.fieldB", null]]});
    let key = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    secrets
        .set_secret("default", plugin, &key, &record.to_string())
        .await
        .unwrap();
    secrets
        .set_secret("default", plugin, "__host_cfg__.fieldA", "partial")
        .await
        .unwrap();
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(secrets.clone());
    let pm = PluginManager::new(
        "desktop",
        &root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(plugin)));
    pm.bootstrap_all(&[plugin.to_string()]).await;
    assert_eq!(
        kernel
            .context()
            .settings()
            .get_raw("plugin:ext.reqsec")
            .unwrap()["fieldA"],
        "old"
    );
    assert_eq!(secrets.get_direct("default", plugin, &key), None);
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn missing_vault_rejects_a_secret_instead_of_claiming_it_is_durable() {
    let root = make_temp_dir("m3a-vault-offline");
    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &root,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let plugin = "ext.reqsec";
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(plugin)));
    pm.bootstrap_all(&[plugin.to_string()]).await;
    let previous = pm.get_plugin_config_versioned(plugin).await.unwrap();
    let err = pm
        .update_plugin_config_checked(
            plugin,
            json!({"fieldA":"new", "fieldB":"", "plainField":"new"}),
            Some(previous.revision),
        )
        .await
        .unwrap_err();
    assert_eq!(err, "CONFIG_VAULT_ERROR");
    let current = pm.get_plugin_config_versioned(plugin).await.unwrap();
    assert_eq!(current.revision, previous.revision);
    assert_eq!(current.config, previous.config);
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&root);
}
