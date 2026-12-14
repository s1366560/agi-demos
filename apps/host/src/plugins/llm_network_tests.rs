//! Route-level recovery tests. Use a persisted rule so no test changes
//! process-wide DNS settings or sends provider credentials.
use super::{as_user, LLM_PLUGIN_ID};
use crate::plugins::llm_and_tools::LlmRouterPlugin;
use agistack_llm::ModelsDevRegistry;
use agistack_runtime::{
    HostKernel, InMemoryScopedStorage, PrincipalContext, RuntimeError, RuntimeResult,
    ScopedStoragePort,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::Notify;

const POLICY: &str = "/network-policy";
const KEY: &str = "network_policy_v1.desktop";

#[derive(Default)]
struct TestStorage {
    data: InMemoryScopedStorage,
    fail: AtomicBool,
    suspend: AtomicBool,
    started: Notify,
    release: Notify,
}

#[async_trait::async_trait]
impl ScopedStoragePort for TestStorage {
    async fn get_value(
        &self,
        tenant: &str,
        plugin: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>> {
        self.data.get_value(tenant, plugin, key).await
    }
    async fn set_value(
        &self,
        tenant: &str,
        plugin: &str,
        key: &str,
        v: Value,
    ) -> RuntimeResult<()> {
        if key == KEY {
            if self.fail.load(Ordering::SeqCst) {
                return Err(RuntimeError::Other("offline".into()));
            }
            if self.suspend.load(Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
        }
        self.data.set_value(tenant, plugin, key, v).await
    }
    async fn delete_value(&self, tenant: &str, plugin: &str, key: &str) -> RuntimeResult<bool> {
        self.data.delete_value(tenant, plugin, key).await
    }
    async fn list_keys(
        &self,
        tenant: &str,
        plugin: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        self.data.list_keys(tenant, plugin, prefix).await
    }
}

async fn mount(kernel: &HostKernel, base: &str) {
    let router = LlmRouterPlugin::new(
        Arc::new(ModelsDevRegistry::new(None, None)),
        None,
        "openai_compatible".into(),
        "fixture".into(),
        base.into(),
    );
    kernel
        .mount_plugin(Arc::new(router), None, None)
        .await
        .unwrap();
}

async fn read(kernel: &HostKernel, p: PrincipalContext) -> Value {
    let (status, v) = as_user(kernel, "GET", POLICY, BTreeMap::new(), None, p).await;
    assert_eq!(status, 200);
    v
}

async fn seed() -> (HostKernel, Arc<TestStorage>, String) {
    let store = Arc::new(TestStorage::default());
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(store.clone());
    mount(&kernel, "https://Old.Example.Org:443/v1").await;
    let v = read(&kernel, PrincipalContext::local_desktop()).await;
    let id = v["endpoints"][0]["id"].as_str().unwrap().to_owned();
    kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
    let rule = json!({"provider":"openai_compatible","host":"old.example.org","actor":"local-owner","updated_at_ms":100});
    store
        .set_value(
            "default",
            LLM_PLUGIN_ID,
            KEY,
            json!({"revision":9,"grants":{(id.clone()):rule}}),
        )
        .await
        .unwrap();
    mount(&kernel, "https://new.example.org/v1").await;
    (kernel, store, id)
}

async fn revoke(kernel: &HostKernel, id: &str) -> u16 {
    let payload = json!({"revision":9,"endpoint_id":id,"enabled":false,"confirmed":false});
    as_user(
        kernel,
        "PUT",
        POLICY,
        BTreeMap::new(),
        Some(payload),
        PrincipalContext::local_desktop(),
    )
    .await
    .0
}

#[tokio::test]
async fn restored_grant_can_be_revoked_offline_once_without_rebinding() {
    let (kernel, store, id) = seed().await;
    let data = read(&kernel, PrincipalContext::local_desktop()).await;
    let old = data["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap();
    assert_eq!(old["enabled"], true);
    assert_eq!(old["available"], false);
    assert_eq!(data["endpoints"][0]["enabled"], false);
    let before = kernel.active_model_metadata().unwrap();
    store.fail.store(true, Ordering::SeqCst);
    assert_eq!(revoke(&kernel, &id).await, 503);
    assert_eq!(
        read(&kernel, PrincipalContext::local_desktop()).await["revision"],
        9
    );
    store.fail.store(false, Ordering::SeqCst);
    let (a, b) = tokio::join!(revoke(&kernel, &id), revoke(&kernel, &id));
    assert!(matches!((a, b), (200, 409) | (409, 200)));
    assert_eq!(before.model, kernel.active_model_metadata().unwrap().model);
    kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
    mount(&kernel, "https://old.example.org/v1").await;
    let restored = read(&kernel, PrincipalContext::local_desktop()).await;
    assert_eq!(restored["revision"], 10);
    assert_eq!(restored["endpoints"][0]["source"], "default");
    kernel.dispose().await;
}

#[tokio::test]
async fn disconnected_client_does_not_cancel_a_started_revocation() {
    let (kernel, store, id) = seed().await;
    store.suspend.store(true, Ordering::SeqCst);
    let other = kernel.clone();
    let caller = tokio::spawn(async move { revoke(&other, &id).await });
    tokio::time::timeout(std::time::Duration::from_secs(4), store.started.notified())
        .await
        .unwrap();
    caller.abort();
    let _ = caller.await;
    store.release.notify_one();
    let state = read(&kernel, PrincipalContext::local_desktop()).await;
    assert_eq!(state["revision"], 10);
    assert_eq!(
        store
            .get_value("default", LLM_PLUGIN_ID, KEY)
            .await
            .unwrap()
            .unwrap()["revision"],
        10
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn cloud_requires_authenticated_platform_admin_and_separates_profile_keys() {
    let (desktop, store, _) = seed().await;
    let cloud = HostKernel::new("cloud");
    cloud.attach_storage_port(store);
    mount(&cloud, "https://old.example.org/v1").await;
    for (auth, role, allowed) in [
        ("local_ipc", "owner", false),
        ("system", "superadmin", false),
        ("jwt", "owner", false),
        ("jwt", "admin", false),
        ("api_key", "superadmin", false),
        ("jwt", "superadmin", true),
    ] {
        let mut p = PrincipalContext::local_desktop();
        p.tenant_id = "other".into();
        p.auth_method = auth.into();
        p.role = role.into();
        let state = read(&cloud, p.clone()).await;
        assert_eq!(state["can_manage"], allowed);
        assert_eq!(state["revision"], 0);
        if !allowed {
            assert_eq!(state["endpoints"], json!([]));
            for (method, path) in [("POST", "/network-policy/check"), ("PUT", POLICY)] {
                assert_eq!(
                    as_user(&cloud, method, path, BTreeMap::new(), None, p.clone())
                        .await
                        .0,
                    403
                );
            }
        }
    }
    cloud.dispose().await;
    desktop.dispose().await;
}
