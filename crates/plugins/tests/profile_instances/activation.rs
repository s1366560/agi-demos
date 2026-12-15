use std::{fs, path::Path, sync::Arc};

use agistack_plugins::{PluginBootstrapOptions, PluginLogQuery, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    HostKernel, PluginDependencySpec, PluginFactory, PluginManifestV2, PluginRuntimeKind,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

use super::{Connector, PACKAGE, ROW};

const CLIENT: &str = "demo.client";

#[derive(Clone)]
struct Client(&'static str);

impl PluginFactory for Client {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new(CLIENT, "Client", "1.0.0", PluginRuntimeKind::NativeModule);
        m.schema_version = "2.1".into();
        m.multi_instance = true;
        m.dependencies.push(PluginDependencySpec {
            target: self.0.into(),
            version_range: None,
            optional: false,
        });
        m
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Client {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }

    async fn activate(&self, _: &ScopedHostApi) -> RuntimeResult<()> {
        Ok(())
    }
}

fn manager(dir: &Path, provider: &'static str) -> Arc<PluginManager> {
    let pm = PluginManager::new(
        "desktop",
        dir,
        HostKernel::new("desktop"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(Connector::default()));
    pm.register_native_plugin(Arc::new(Client(provider)));
    pm
}

#[tokio::test]
async fn cascade_restores_a_previously_active_instance_but_never_starts_a_fresh_one() {
    let tmp = tempfile::tempdir().unwrap();
    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[]).await;
    pm.insert_plugin_row_at_revision(CLIENT, ROW, 0)
        .await
        .unwrap();
    pm.toggle_plugin(PACKAGE, true, true).await.unwrap();
    let registry = pm.runtime().plugin_registry();
    assert!(!registry.is_active(ROW));
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    pm.toggle_plugin(PACKAGE, false, true).await.unwrap();
    assert!(!registry.is_active(ROW));
    pm.toggle_plugin(PACKAGE, true, true).await.unwrap();
    assert!(registry.is_active(ROW));
    pm.toggle_plugin(ROW, false, false).await.unwrap();
    pm.toggle_plugin(PACKAGE, true, true).await.unwrap();
    assert!(!registry.is_active(ROW));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn deleted_dependent_cannot_transfer_cascade_state_to_a_new_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[]).await;
    pm.insert_plugin_row_at_revision(CLIENT, ROW, 0)
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    pm.toggle_plugin(PACKAGE, false, true).await.unwrap();
    pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap();
    pm.insert_plugin_row_at_revision(CLIENT, ROW, 4)
        .await
        .unwrap();
    pm.toggle_plugin(PACKAGE, true, true).await.unwrap();
    assert!(pm.runtime().plugin_registry().is_active(CLIENT));
    assert!(!pm.runtime().plugin_registry().is_active(ROW));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn deleted_provider_cannot_transfer_its_dependents_to_a_new_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let pm = manager(tmp.path(), ROW);
    pm.bootstrap_all(&[PACKAGE.into()]).await;
    pm.insert_plugin_row_at_revision(PACKAGE, ROW, 0)
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    pm.toggle_plugin(CLIENT, true, false).await.unwrap();
    pm.toggle_plugin(ROW, false, true).await.unwrap();
    pm.remove_plugin_row_at_revision(ROW, 4).await.unwrap();
    pm.insert_plugin_row_at_revision(PACKAGE, ROW, 5)
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, true).await.unwrap();
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert!(!pm.runtime().plugin_registry().is_active(CLIENT));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn explicit_instance_toggle_survives_changes_in_packaged_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[]).await;
    pm.insert_plugin_row_at_revision(PACKAGE, ROW, 0)
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    pm.kernel().dispose().await;

    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[PACKAGE.into()]).await;
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    pm.toggle_plugin(ROW, false, false).await.unwrap();
    pm.kernel().dispose().await;

    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[]).await;
    assert!(!pm.runtime().plugin_registry().is_active(ROW));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn conflicting_disk_packages_are_ignored_without_blocking_normal_or_safe_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let pm = manager(tmp.path(), PACKAGE);
    pm.bootstrap_all(&[]).await;
    pm.insert_plugin_row_at_revision(PACKAGE, ROW, 0)
        .await
        .unwrap();
    pm.toggle_plugin(ROW, true, false).await.unwrap();
    pm.kernel().dispose().await;

    let profile = tmp.path().join("profiles/desktop");
    let patch = profile.join("profile.patch.yaml");
    let original = fs::read(&patch).unwrap();
    let external = "demo.external";
    for id in [PACKAGE, ROW, external] {
        let dir = profile.join("installed").join(id);
        fs::create_dir_all(&dir).unwrap();
        let manifest = PluginManifestV2::new(id, "Disk", "1.0.0", PluginRuntimeKind::Declarative);
        fs::write(
            dir.join("agistack-plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }
    for disable_external_plugins in [false, true] {
        let pm = manager(tmp.path(), PACKAGE);
        pm.bootstrap_with_options(
            &[],
            PluginBootstrapOptions {
                disable_external_plugins,
            },
        )
        .await;
        let (views, revision) = pm.list_plugins_versioned().await.unwrap();
        assert_eq!(revision, 2);
        for id in [PACKAGE, ROW] {
            let view = views.iter().find(|v| v.id == id).unwrap();
            assert!(view.enabled);
            assert_eq!(view.kind, PluginRuntimeKind::NativeModule);
            assert!(!view.can_uninstall);
            assert!(pm
                .logs()
                .query(&PluginLogQuery {
                    plugin_id: Some(id.into()),
                    level: Some("warn".into()),
                    ..Default::default()
                })
                .iter()
                .any(|log| log.details["code"] == "plugin_manager/row_conflict"));
        }
        assert!(pm.runtime().plugin_registry().is_active(CLIENT));
        let disk = views.iter().find(|v| v.id == external).unwrap();
        assert!(disk.can_uninstall);
        assert_eq!(disk.enabled, !disable_external_plugins);
        assert_eq!(fs::read(&patch).unwrap(), original);
        if disable_external_plugins {
            assert_eq!(
                pm.remove_plugin_row_at_revision(ROW, revision)
                    .await
                    .unwrap(),
                3
            );
        }
        pm.kernel().dispose().await;
    }
}
