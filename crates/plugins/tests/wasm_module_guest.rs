//! Run with the actual standalone wasm32 guest produced by "make wasm".
use std::sync::Arc;

use agistack_plugins::{PluginInstallRequest, PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::{WasmModuleHost, WasmtimePtcRuntime};
use agistack_runtime::*;
use async_trait::async_trait;
use serde_json::{json, Value};

const ID: &str = "agistack.observability";

struct Agent;

#[async_trait]
impl ZeroPrivilegePlugin for Agent {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = PluginManifestV2::new(
            "test.agent",
            "Agent",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        manifest.provides.push("capability:agent-runtime".into());
        manifest
            .permissions
            .required
            .push("event:handle:agent.*".into());
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            "agent.*",
            Arc::new(|event| {
                Box::pin(async move {
                    Ok(json!({
                        "source": event.source_plugin, "topic": event.topic,
                        "tenant": event.tenant_id, "user": event.user_id,
                        "admin": event.caller_superadmin, "payload": event.payload
                    }))
                })
            }),
        )
    }
}

fn request(path: &str, tenant: &str) -> PluginHttpRequest {
    PluginHttpRequest {
        method: "GET".into(),
        plugin_id: ID.into(),
        relative_path: path.into(),
        full_path: format!("/api/v1/p/{ID}{path}"),
        path_params: Default::default(),
        query: [
            ("kind".into(), "routing".into()),
            ("limit".into(), "5".into()),
        ]
        .into(),
        headers: Default::default(),
        body: vec![],
        principal: PrincipalContext::anonymous(tenant),
        trace_id: String::new(),
    }
}

#[tokio::test]
#[ignore = "requires AGISTACK_TEST_GUEST from make wasm"]
async fn observability_guest_routes_use_the_host_caller_and_live_grants() {
    let bytes =
        std::fs::read(std::env::var_os("AGISTACK_TEST_GUEST").expect("set AGISTACK_TEST_GUEST"))
            .unwrap();
    let manifest: PluginManifestV2 = toml::from_str(include_str!(
        "../../../plugins/agistack.observability/agistack-plugin.toml"
    ))
    .unwrap();
    let manifest = manifest.into_wasm_module();
    let module = Arc::new(WasmModuleHost::compile(&bytes, manifest.clone()).unwrap());
    let kernel = HostKernel::new("cloud");
    assert!(kernel
        .mount_plugin(module.clone(), None, None)
        .await
        .is_err());
    kernel
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("source");
    std::fs::create_dir_all(package.join("backend")).unwrap();
    std::fs::write(package.join("backend/plugin.wasm"), bytes).unwrap();
    std::fs::create_dir_all(package.join("ui")).unwrap();
    std::fs::write(package.join("ui/client.mjs"), "export default () => null;").unwrap();
    let source = package.join("agistack-plugin.json");
    std::fs::write(&source, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let manager = PluginManager::new(
        "cloud",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let install = || async {
        let task = manager
            .enqueue_install(PluginInstallRequest {
                spec: package.to_str().unwrap().into(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        manager.tasks().wait_for(&task.id, 90_000).await.unwrap()
    };
    let done = install().await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    // Mismatched guest declarations cannot replace the authorized instance.
    let mut tampered = manifest.clone();
    tampered.permissions.required.push("storage:kv:self".into());
    std::fs::write(&source, serde_json::to_vec(&tampered).unwrap()).unwrap();
    let failed = install().await;
    assert_eq!(failed.status, PluginTaskStatus::Failed, "{failed:?}");
    assert!(failed.error.unwrap().contains("manifest mismatch"));
    assert_eq!(manager.patch_revision().unwrap(), 1);
    assert_eq!(
        kernel.active_manifest(ID).unwrap().permissions,
        manifest.permissions
    );
    let audit = kernel.routes().match_route(ID, "GET", "/audit").unwrap();
    let summary = kernel.routes().match_route(ID, "GET", "/summary").unwrap();
    for tenant in ["tenant-a", "tenant-a", "tenant-b"] {
        let response = (audit.handler)(request("/audit", tenant)).await;
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(response.body.as_bytes().unwrap()).unwrap(),
            json!({"source": ID, "tenant": tenant, "user": "anonymous", "admin": false,
                "topic": "agent.audit.list", "payload": {"limit": 5, "kind": "routing"}})
        );
        assert!(kernel
            .events()
            .recent_events(Some(tenant), 10)
            .iter()
            .any(|event| event.source_plugin == ID
                && event.topic == "agent.audit.list"
                && event.delivered_count == 1));
    }
    let response = (summary.handler)(request("/summary", "tenant-b")).await;
    assert_eq!(response.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(response.body.as_bytes().unwrap()).unwrap()["topic"],
        "agent.telemetry.summary"
    );
    kernel
        .permissions()
        .set_plugin_grants(ID, vec!["route:register:/audit".into()]);
    assert_eq!(
        (audit.handler)(request("/audit", "tenant-b")).await.status,
        503
    );
    assert!(kernel
        .permissions()
        .audit_log(10)
        .iter()
        .any(|entry| entry.plugin_id == ID
            && !entry.allowed
            && entry.capability == "event:request:agent.audit.list"));
    let task = manager.enqueue_uninstall(ID).unwrap();
    let done = manager.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(kernel.routes().match_route(ID, "GET", "/audit").is_none());
    assert_eq!(
        (audit.handler)(request("/audit", "tenant-b")).await.status,
        403
    );
    kernel.dispose().await;
}

#[test]
fn compiled_modules_require_v21_and_a_relative_binary_path() {
    let mut manifest = PluginManifestV2::new(
        "test.binary",
        "Binary",
        "1.0.0",
        PluginRuntimeKind::WasmModule,
    );
    manifest.runtime.entry = Some("backend/plugin.wasm".into());
    assert!(manifest.validate().is_err());
    manifest.schema_version = "2.1".into();
    assert!(manifest.validate().is_ok());
    for path in [
        "../p.wasm",
        "/tmp/p.wasm",
        "C:/p.wasm",
        "p.js",
        "a/../p.wasm",
        "",
    ] {
        manifest.runtime.entry = Some(path.into());
        assert!(manifest.validate().is_err(), "{path}");
    }
}
