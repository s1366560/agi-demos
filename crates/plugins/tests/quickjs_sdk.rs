//! Exercise the actual TypeScript bundle with the package installer, Wasmtime,
//! and the scoped event, route and storage APIs. No mock bridge is involved.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use agistack_plugins::{PluginInstallRequest, PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use serde_json::{json, Value};

#[tokio::test]
#[ignore = "requires pnpm install; run pnpm --filter @agistack/plugin-sdk test:quickjs"]
async fn compiled_quickjs_plugin_runs_with_scoped_grants() {
    let dir = std::env::temp_dir().join(format!("agistack-sdk-{}", uuid::Uuid::new_v4()));
    let package = dir.join("package");
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/plugin-sdk");
    let status = Command::new("node")
        .current_dir(sdk)
        .args(["cli.mjs", "example"])
        .arg(&package)
        .status()
        .expect("run QuickJS plugin compiler");
    assert!(status.success());

    let kernel = HostKernel::new("desktop");
    let manager = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let task = manager
        .enqueue_install(PluginInstallRequest {
            spec: package.to_str().unwrap().into(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let done = manager.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");

    let principal = PrincipalContext::local_desktop();
    let event =
        |topic: &str, payload: Value| EventEnvelope::new(topic, "client", &principal, payload);
    let output = kernel
        .events()
        .request(event(
            "tools.invoke.sdk_echo",
            json!({"arguments": {"text": "Hello"}}),
        ))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(output["output"].as_str().unwrap()).unwrap(),
        json!({"message": "Hello"})
    );

    let route = kernel
        .routes()
        .match_route("example.echo", "POST", "/echo")
        .unwrap();
    let request = || PluginHttpRequest {
        method: "POST".into(),
        plugin_id: "example.echo".into(),
        relative_path: "/echo".into(),
        full_path: "/api/v1/p/example.echo/echo".into(),
        path_params: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: br#"{"text":"Hello"}"#.to_vec(),
        principal: principal.clone(),
        trace_id: "test".into(),
    };
    let response = (route.handler)(request()).await;
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(response.body_bytes())
    );
    let last = kernel
        .events()
        .request(event("example.last", json!({})))
        .await
        .unwrap();
    assert_eq!(last, json!({"text": "Hello"}));
    kernel
        .permissions()
        .set_plugin_grants("example.echo", vec!["route:register:/echo".into()]);
    assert_eq!((route.handler)(request()).await.status, 403);

    kernel.dispose().await;
    std::fs::remove_dir_all(dir).unwrap();
}
