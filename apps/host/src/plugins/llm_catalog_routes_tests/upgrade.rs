//! Exercise the same service factory and private lifecycle view used during a
//! live upgrade, including a pending write to the shared active binding.
use super::*;
use agistack_runtime::{PluginFactory, RuntimeResult, ScopedStoragePort};
use std::sync::Mutex;
use tokio::sync::Notify;

#[derive(Default)]
struct BlockFirstWrite {
    value: Mutex<Option<Value>>,
    release: Notify,
}

#[async_trait::async_trait]
impl ScopedStoragePort for BlockFirstWrite {
    async fn get_value(&self, _: &str, _: &str, key: &str) -> RuntimeResult<Option<Value>> {
        if key == "realtime_binding" {
            return Ok(None);
        }
        assert_eq!(key, "active_binding");
        Ok(self.value.lock().unwrap().clone())
    }

    async fn set_value(&self, _: &str, _: &str, key: &str, value: Value) -> RuntimeResult<()> {
        assert_eq!(key, "active_binding");
        if self.value.lock().unwrap().is_none() {
            self.release.notified().await;
        }
        *self.value.lock().unwrap() = Some(value);
        Ok(())
    }

    async fn delete_value(&self, _: &str, _: &str, _: &str) -> RuntimeResult<bool> {
        Ok(self.value.lock().unwrap().take().is_some())
    }

    async fn list_keys(&self, _: &str, _: &str, _: &str) -> RuntimeResult<Vec<String>> {
        Ok(vec![])
    }
}

#[tokio::test]
async fn configuration_and_replacement_share_one_writer_until_publication() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let store = Arc::new(BlockFirstWrite::default());
        let kernel = HostKernel::new("desktop");
        kernel.attach_storage_port(store.clone());
        let factory = LlmRouterFactory::new(
            Arc::new(ModelsDevRegistry::builtin_only()),
            None,
            "local".into(),
            "echo".into(),
            String::new(),
        );
        let mount = || {
            kernel.mount_plugin(
                factory.build(),
                Some(json!({"auto_sync_catalog":false})),
                None,
            )
        };
        mount().await.unwrap();
        let configure = |model: &str| {
            Box::pin(call_plugin_route(
                &kernel,
                "POST",
                "/configure",
                BTreeMap::new(),
                Some(json!({"provider_id":"ollama", "model":model, "activate":true})),
            ))
        };
        let mut first = configure("alpha");
        assert!(futures::poll!(&mut first).is_pending());
        let batch = kernel.defer_lifecycle([LLM_PLUGIN_ID].into_iter()).unwrap();
        let view = batch.view();
        view.run(kernel.unload_plugin(LLM_PLUGIN_ID, false))
            .await
            .unwrap();
        let mut candidate = Box::pin(view.run(mount()));
        assert!(
            futures::poll!(&mut candidate).is_pending(),
            "candidate raced an uncommitted provider"
        );
        store.release.notify_one();
        assert_eq!(first.await.0, 200);
        candidate.await.unwrap();

        let mut stale = configure("stale");
        assert!(
            futures::poll!(&mut stale).is_pending(),
            "V1 wrote during the publication window"
        );
        batch.commit().await;
        assert_eq!(stale.await.0, 409);
        assert_eq!(kernel.active_model_metadata().unwrap().model, "alpha");
        assert_eq!(
            store.value.lock().unwrap().as_ref().unwrap()["model"],
            "alpha"
        );
        assert_eq!(configure("beta").await.0, 200);

        // Rolling back a second draft must release the writer to the live owner.
        let batch = kernel.defer_lifecycle([LLM_PLUGIN_ID].into_iter()).unwrap();
        let view = batch.view();
        view.run(kernel.unload_plugin(LLM_PLUGIN_ID, false))
            .await
            .unwrap();
        view.run(mount()).await.unwrap();
        let mut kept = configure("gamma");
        assert!(futures::poll!(&mut kept).is_pending());
        batch.rollback().await;
        assert_eq!(kept.await.0, 200);
        assert_eq!(kernel.active_model_metadata().unwrap().model, "gamma");
        assert_eq!(
            store.value.lock().unwrap().as_ref().unwrap()["model"],
            "gamma"
        );
        kernel.dispose().await;
    })
    .await
    .expect("writer leaked by replacement");
}

// Supply the stream-service marker directly to exercise the signed-candidate
// adapter in ordinary Rust tests, independently of the optional Wasm toolchain.
struct StreamCandidate;

#[async_trait::async_trait]
impl agistack_runtime::scoped_api::service::GuestServiceGate for StreamCandidate {
    async fn select(&self, _: PrincipalContext, operation: &str) -> RuntimeResult<String> {
        assert_eq!(operation, "event:request:host.service.llm-router");
        Ok("llm-router".into())
    }
}

#[async_trait::async_trait]
impl agistack_runtime::ZeroPrivilegePlugin for StreamCandidate {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        agistack_llm_router::manifest()
    }

    async fn activate(&self, host: &agistack_runtime::ScopedHostApi) -> RuntimeResult<()> {
        host.activate_guest_service(Arc::new(Self)).await
    }
}

#[tokio::test]
async fn failed_candidate_restore_keeps_the_previous_model_instead_of_echo() {
    let store = Arc::new(BlockFirstWrite::default());
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(store.clone());
    let factory = Arc::new(LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    ));
    let adapter = factory.clone();
    kernel
        .register_guest_adapter(agistack_llm_router::manifest(), move || adapter)
        .unwrap();
    let config = || Some(json!({"auto_sync_catalog":false}));
    kernel
        .mount_plugin(factory.build(), config(), None)
        .await
        .unwrap();
    store.release.notify_one();
    let result = call_plugin_route(
        &kernel,
        "POST",
        "/configure",
        BTreeMap::new(),
        Some(json!({"provider_id":"ollama", "model":"alpha", "activate":true})),
    )
    .await;
    assert_eq!(result.0, 200);
    let (_, original) = kernel.active_model_handle::<BoundModelHandle>().unwrap();

    for invalid in [
        json!({"provider":"removed-model-service","model":"former","base_url":""}),
        json!({"provider":"ollama","model":false,"base_url":""}),
        json!({"provider":"local","model":"wrong-model","base_url":""}),
        json!({"provider":"openai","model":"gpt-4o","base_url":"https://missing.example/v1"}),
    ] {
        *store.value.lock().unwrap() = Some(invalid.clone());
        let batch = kernel.defer_lifecycle([LLM_PLUGIN_ID].into_iter()).unwrap();
        let view = batch.view();
        view.run(kernel.unload_plugin(LLM_PLUGIN_ID, false))
            .await
            .unwrap();
        let mounted = view
            .run(kernel.mount_plugin(Arc::new(StreamCandidate), config(), None))
            .await;
        assert!(
            mounted.is_err(),
            "candidate accepted invalid binding {invalid}"
        );
        batch.rollback().await;
        let (meta, live) = kernel.active_model_handle::<BoundModelHandle>().unwrap();
        assert!(Arc::ptr_eq(&original, &live));
        assert_eq!(meta.model, "alpha");
    }
    // A new installation without a persisted selection can still bootstrap.
    *store.value.lock().unwrap() = None;
    kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
    kernel
        .mount_plugin(Arc::new(StreamCandidate), config(), None)
        .await
        .unwrap();
    assert_eq!(kernel.active_model_metadata().unwrap().model, "echo");
    kernel.dispose().await;
}
