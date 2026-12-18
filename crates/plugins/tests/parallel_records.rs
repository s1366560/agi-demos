//! Execute two independent real modules on the same append-only storage port.
use agistack_ptc_wasm::WasmModuleHost;
use agistack_runtime::*;
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

const ID: &str = "agistack.deliverables";

struct Agent;

#[async_trait]
impl ZeroPrivilegePlugin for Agent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "agistack.agent-runtime",
            "Agent",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        manifest.provides.push("capability:agent-runtime".into());
        manifest
            .permissions
            .required
            .push("event:handle:agent.command.authorize".into());
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            "agent.command.authorize",
            Arc::new(|event| Box::pin(async move { Ok(event.payload) })),
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AGISTACK_TEST_RECORDS from make wasm"]
async fn draining_and_current_modules_share_one_idempotent_history() {
    let bytes = std::fs::read(std::env::var_os("AGISTACK_TEST_RECORDS").unwrap()).unwrap();
    let manifest: PluginManifestV2 = toml::from_str(include_str!(
        "../../../plugins/agistack.deliverables/agistack-plugin.toml"
    ))
    .unwrap();
    let manifest = manifest.into_wasm_module();
    let module = || Arc::new(WasmModuleHost::compile(&bytes, manifest.clone()).unwrap());
    let kernel = HostKernel::new("desktop");
    let storage = Arc::new(InMemoryScopedStorage::new());
    kernel.attach_storage_port(storage.clone());
    kernel
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    kernel.mount_plugin(module(), None, None).await.unwrap();
    let caller = PrincipalContext::local_desktop();
    let bus = kernel.events();
    let bind = || bus.bind_execution(&ScopePath::Global, &caller).unwrap();
    let old = bind();
    let change = kernel.defer_lifecycle([ID].into_iter()).unwrap();
    change.preserve_executions(ID).unwrap();
    change
        .view()
        .run(async {
            change.retire_provider(&manifest).unwrap();
            kernel.mount_plugin(module(), None, None).await.unwrap();
        })
        .await;
    change.commit().await;
    let current = bind();
    let send = |id: &str, content: &str| {
        bus.request_to(ID,EventEnvelope::new(
        "tools.invoke.present_deliverable","agistack.agent-runtime",&caller,
        json!({"session_id":"s","call_id":id,"arguments":{"title":"report","kind":"report","content":content}}),
    ))
    };

    let (a, b) = tokio::join!(
        old.run(send("same", "one")),
        current.run(send("same", "one"))
    );
    let saved = a.unwrap();
    assert_eq!(saved, b.unwrap());
    let conflict = current.run(send("same", "different")).await.unwrap_err();
    assert!(conflict.to_string().contains("conflict"), "{conflict}");
    assert_eq!(old.run(send("same", "one")).await.unwrap(), saved);
    let (a, b) = tokio::join!(old.run(send("a", "two")), current.run(send("b", "three")));
    assert_ne!(a.unwrap(), b.unwrap());
    let keys = storage
        .list_keys(&caller.tenant_id, ID, "cards:1:s:")
        .await
        .unwrap();
    assert_eq!(keys.len(), 3);
    for (index, key) in keys.iter().enumerate() {
        assert!(key.starts_with(&format!("cards:1:s:{index:016}:")), "{key}");
    }
    drop((old, current));
    kernel.dispose().await;
}
