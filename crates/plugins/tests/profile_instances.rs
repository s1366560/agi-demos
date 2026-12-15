use std::sync::{Arc, Mutex};

use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::*;
use async_trait::async_trait;
use serde_json::json;

#[path = "profile_instances/activation.rs"]
mod activation;

const PACKAGE: &str = "demo.connector";
const ROW: &str = "demo.secondary";

#[derive(Default, Clone)]
struct Connector(Arc<Mutex<Vec<ScopedHostApi>>>);

impl PluginFactory for Connector {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            PACKAGE,
            "Connector",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.schema_version = "2.1".into();
        m.multi_instance = true;
        m.permissions.required = vec!["storage:kv:self".into()];
        m.permissions.declares.push(DeclaredPermission {
            id: "demo.connector:read".into(),
            description: "Read data".into(),
            default_roles: vec!["reader".into()],
        });
        m.settings.defaults = json!({"prefix":"base"});
        m
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for Connector {
    fn manifest(&self) -> PluginManifestV2 {
        PluginFactory::manifest(self)
    }
    async fn activate(&self, h: &ScopedHostApi) -> RuntimeResult<()> {
        self.0.lock().unwrap().push(h.clone());
        Ok(())
    }
}

#[tokio::test]
async fn rows_keep_package_identity_but_never_inherit_the_default_storage_or_grants() {
    let tmp = tempfile::tempdir().unwrap();
    let connector = Connector::default();
    let boot = || {
        let pm = PluginManager::new(
            "desktop",
            tmp.path(),
            HostKernel::new("desktop"),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(connector.clone()));
        pm
    };
    let pm = boot();
    pm.bootstrap_all(&[]).await;
    let base = connector.0.lock().unwrap()[0].clone();
    assert!(pm
        .insert_plugin_row_at_revision(PACKAGE, "host", 0)
        .await
        .is_err());
    base.storage_set("a", "marker", json!("base"))
        .await
        .unwrap();
    assert!(pm
        .insert_plugin_row_at_revision(PACKAGE, PACKAGE, 0)
        .await
        .is_err());
    assert_eq!(
        pm.insert_plugin_row_at_revision(PACKAGE, ROW, 0)
            .await
            .unwrap(),
        1
    );
    assert!(!pm.runtime().plugin_registry().is_active(ROW));
    pm.update_plugin_config_at_revision(ROW, json!({"prefix":"custom"}), Some(1), Some(1))
        .await
        .unwrap();
    pm.toggle_plugin_at_revision(ROW, true, false, Some(2))
        .await
        .unwrap();
    let other = connector.0.lock().unwrap().last().unwrap().clone();
    assert_eq!(other.plugin_id(), ROW);
    assert_eq!(other.package_id(), PACKAGE);
    assert_eq!(other.settings_get()["prefix"], "custom");
    assert_eq!(base.settings_get()["prefix"], "base");
    assert_eq!(other.storage_get("a", "marker").await.unwrap(), None);
    other
        .storage_set("a", "marker", json!("secondary"))
        .await
        .unwrap();
    assert_eq!(other.storage_get("b", "marker").await.unwrap(), None);
    assert_eq!(
        base.storage_get("a", "marker").await.unwrap(),
        Some(json!("base"))
    );
    pm.kernel().permissions().revoke_plugin_grants(ROW);
    assert!(other.storage_get("a", "marker").await.is_err());
    assert!(base.storage_get("a", "marker").await.is_ok());
    pm.kernel().dispose().await;
    let pm = boot();
    pm.bootstrap_all(&[]).await;
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert_eq!(pm.get_plugin_config(ROW).await.unwrap()["prefix"], "custom");
    assert!(pm.remove_plugin_row_at_revision(ROW, 2).await.is_err());
    assert!(pm.runtime().plugin_registry().is_active(ROW));
    assert_eq!(pm.remove_plugin_row_at_revision(ROW, 3).await.unwrap(), 4);
    assert!(!pm.runtime().plugin_registry().is_active(ROW));
    assert!(pm.runtime().plugin_registry().is_active(PACKAGE));
    assert!(pm.get_plugin_config(ROW).await.is_err());
    let permissions = pm.kernel().permissions();
    assert!(permissions
        .effective_permissions_for_role("reader")
        .contains("demo.connector:read"));
    pm.toggle_plugin(PACKAGE, false, false).await.unwrap();
    assert!(!permissions
        .effective_permissions_for_role("reader")
        .contains("demo.connector:read"));
    pm.kernel().dispose().await;
}

#[path = "profile_instances/vault.rs"]
mod vault;
