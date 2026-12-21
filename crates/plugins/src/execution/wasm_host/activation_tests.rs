use super::*;
use crate::execution::PackageZeroPrivilegePlugin;
use crate::{PluginInstallRequest, PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;

const ID: &str = "demo.preflight";
const REJECT: &str = r#"
    async function activate() { throw new Error("private-js-diagnostic"); }
    function handleRoute() { return { status: 200, body: "replacement" }; }
"#;

fn write_package(dir: &Path, version: &str, js: &str) -> PackageZeroPrivilegePlugin {
    let spec = json!({
        "schema_version":"2.0", "id": ID, "name":"Preflight", "version":version,
        "runtime":{"kind":"wasm_js","entry":"index.js","allowed_host_tools":["read"]},
        "permissions":{"required":["route:register:/version","event:request:probe.read","secret:self"]},
        "routes":[{"method":"GET","path":"/version"}],
        "settings":{"secret_fields":["nested.value"],"defaults":{"prefix":"ok"}}
    });
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("agistack-plugin.json"), spec.to_string()).unwrap();
    std::fs::write(dir.join("index.js"), js).unwrap();
    PackageZeroPrivilegePlugin {
        sidecars: Default::default(),
        replacing: false,
        package_dir: dir.to_owned(),
        manifest: serde_json::from_value(spec).unwrap(),
        ptc: Arc::new(WasmtimePtcRuntime::new()),
        signed_js: None,
        compiled: None,
    }
}

async fn read_route(kernel: &HostKernel, tenant: &str) -> Value {
    let matched = kernel.routes().match_route(ID, "GET", "/version").unwrap();
    let response = (matched.handler)(PluginHttpRequest {
        method: "GET".into(),
        plugin_id: ID.into(),
        relative_path: "/version".into(),
        full_path: format!("/api/v1/p/{ID}/version"),
        path_params: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: Vec::new(),
        principal: PrincipalContext::anonymous(tenant),
        trace_id: "test".into(),
    })
    .await;
    assert_eq!(response.status, 200);
    serde_json::from_slice(response.body_bytes()).unwrap()
}

#[tokio::test]
async fn rejects_guest_activation_before_publishing_routes_or_using_host_privileges() {
    let dir = tempfile::tempdir().unwrap();
    for script in [
        REJECT,
        "async function activate(host) { await host.events.request('probe.read', {}); }",
        "async function activate(host) { await host.secret.get('key'); }",
        "async function activate() { await tools.read({}); }",
    ] {
        let kernel = HostKernel::new("desktop");
        let plugin = write_package(dir.path(), "1.0.0", script);
        let error = kernel
            .mount_plugin(Arc::new(plugin), None, None)
            .await
            .expect_err("activation must fail")
            .to_string();
        assert!(error.contains("QuickJS activation failed"), "{error}");
        assert!(!error.contains("private-js-diagnostic"));
        assert!(kernel.routes().match_route(ID, "GET", "/version").is_none());
        assert!(!kernel.context().plugin_registry().is_active(ID));
        assert!(!kernel
            .events()
            .recent_events(None, 100)
            .iter()
            .any(|e| e.topic == "probe.read"));
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn preflight_has_no_caller_or_secrets_and_real_principals_activate_independently() {
    let dir = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    let plugin = write_package(
        dir.path(),
        "1.0.0",
        r#"
        let seen;
        function activate(host, config) {
            if (!input.request) {
                if (input.principal || config.nested.value !== "[REDACTED]" || config.prefix !== "ok")
                    throw Error("incorrect preflight context");
                seen = "preflight";
            } else {
                seen = input.request.principal.tenant_id;
            }
        }
        function handleRoute() { return { status: 200, body: seen }; }
    "#,
    );
    kernel
        .mount_plugin(
            Arc::new(plugin),
            Some(json!({
                "prefix":"ok", "nested":{"value":"sample-config-value"}
            })),
            None,
        )
        .await
        .unwrap();
    for tenant in ["one", "two", "one"] {
        assert_eq!(read_route(&kernel, tenant).await, tenant);
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn failed_replacement_restores_previous_route_artifact_and_patch_revision() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let active = "function handleRoute(){ return {status: 200, body:'original'}; }";
    write_package(&source, "1.0.0", active);
    let kernel = HostKernel::new("desktop");
    let manager = PluginManager::new(
        "desktop",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let install = || async {
        let task = manager
            .enqueue_install(PluginInstallRequest {
                spec: source.to_str().unwrap().into(),
                allow_incompatible: false,
                accept_risk: false,
                risk_reason: None,
            })
            .unwrap();
        manager.tasks().wait_for(&task.id, 90_000).await.unwrap()
    };
    let initial = install().await;
    assert_eq!(initial.status, PluginTaskStatus::Done, "{initial:?}");
    assert_eq!(read_route(&kernel, "one").await, "original");
    let revision = manager.patch_revision().unwrap();
    write_package(&source, "2.0.0", REJECT);
    let failed = install().await;
    assert_eq!(failed.status, PluginTaskStatus::Failed, "{failed:?}");
    let message = failed.error.unwrap();
    assert!(message.contains("QuickJS activation failed"));
    assert!(!message.contains("private-js-diagnostic"));
    assert_eq!(manager.patch_revision().unwrap(), revision);
    assert_eq!(kernel.active_manifest(ID).unwrap().version, "1.0.0");
    assert_eq!(read_route(&kernel, "one").await, "original");
    let file = dir
        .path()
        .join("profiles/desktop/installed")
        .join(ID)
        .join("index.js");
    assert_eq!(std::fs::read_to_string(file).unwrap(), active);
    kernel.dispose().await;
}
