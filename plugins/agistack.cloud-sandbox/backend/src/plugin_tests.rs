use std::sync::Arc;
use std::time::Duration;

use agistack_cloud_sandbox_contracts::CloudSandboxStatusDto;
use agistack_harness::event_contracts::TOPIC_SANDBOX_PROVIDER_DEGRADED;
use agistack_plugin_sdk::native::{PluginHttpBody, PluginHttpRequest};
use agistack_runtime::{HostKernel, PrincipalContext, SandboxExecRequest};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_sandbox_provider::{
    BoundCloudSandboxHandle, CloudSandboxProvider, MockCloudSandboxProvider,
};
use serde_json::{json, Value};

use super::*;

fn body_bytes(resp: agistack_plugin_sdk::native::PluginHttpResponse) -> Vec<u8> {
    match resp.body {
        PluginHttpBody::Bytes(b) => b,
        PluginHttpBody::Stream(_) => panic!("expected buffered bytes body"),
    }
}

async fn call_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> agistack_plugin_sdk::native::PluginHttpResponse {
    let matched = kernel
        .routes()
        .match_route("agistack.cloud-sandbox", method, path)
        .unwrap_or_else(|| panic!("route {method} {path} must exist"));
    (matched.handler)(PluginHttpRequest {
        method: method.into(),
        plugin_id: "agistack.cloud-sandbox".into(),
        relative_path: path.into(),
        full_path: format!("/api/v1/p/agistack.cloud-sandbox{path}"),
        query: Default::default(),
        headers: Default::default(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        path_params: Default::default(),
        principal: PrincipalContext::system(),
        trace_id: String::new(),
    })
    .await
}

#[tokio::test]
async fn cloud_sandbox_plugin_binds_hot_switches_and_auto_unbinds_on_unload() {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockCloudSandboxProvider::with_id(
        "mock",
        "Mock Cloud Sandbox",
        dir.path().to_path_buf(),
    ));
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(mock);
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let meta = kernel.active_sandbox_provider_metadata().unwrap();
    assert_eq!(meta.provider_id, "cubesandbox");

    let resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "active_provider": "mock" })),
    )
    .await;
    assert_eq!(resp.status, 200);

    let meta_after = kernel.active_sandbox_provider_metadata().unwrap();
    assert_eq!(meta_after.provider_id, "mock");

    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    assert!(kernel.active_sandbox_provider_metadata().is_none());
}

#[tokio::test]
async fn configure_persists_across_reload_and_refreshes_all_providers() {
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "active_provider": "cubesandbox",
            "fallback_provider": "docker",
            "fallback_enabled": true,
            "docker_image": "custom/execd:v2",
            "allow_internet_access": true,
            "cubesandbox_api_url": "http://127.0.0.1:3999"
        })),
    )
    .await;
    let resp_status = resp.status;
    let resp_bytes = body_bytes(resp);
    assert_eq!(
        resp_status,
        200,
        "body={}",
        String::from_utf8_lossy(&resp_bytes)
    );

    let status_resp = call_route(&kernel, "GET", "/status", None).await;
    assert_eq!(status_resp.status, 200);
    let status: CloudSandboxStatusDto = serde_json::from_slice(&body_bytes(status_resp)).unwrap();
    assert_eq!(status.active_provider, "cubesandbox");
    assert_eq!(status.effective_provider, "cubesandbox");
    assert_eq!(status.fallback_provider.as_deref(), Some("docker"));
    assert!(status.fallback_enabled);
    assert!(!status.degraded);
    assert_eq!(status.docker_image, "custom/execd:v2");
    assert!(status.allow_internet_access);
    assert_eq!(status.cubesandbox_api_url, "http://127.0.0.1:3999");

    // Verify inactive provider ("docker") in the registry was also refreshed!
    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let docker = bound.0.registry().get("docker").unwrap();
    let docker_health = docker.health_check().await.unwrap();
    assert!(
        docker_health.message.contains("custom/execd:v2") || !docker_health.healthy,
        "docker provider must be refreshed; msg={}",
        docker_health.message
    );

    // Reject os_local fallback fail-closed.
    let bad = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "fallback_provider": "os_local", "fallback_enabled": true })),
    )
    .await;
    assert_eq!(bad.status, 400);

    // Unload and re-mount on the same HostKernel (retaining ScopedStoragePort).
    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let reloaded_resp = call_route(&kernel, "GET", "/status", None).await;
    assert_eq!(reloaded_resp.status, 200);
    let reloaded: CloudSandboxStatusDto =
        serde_json::from_slice(&body_bytes(reloaded_resp)).unwrap();
    assert_eq!(reloaded.docker_image, "custom/execd:v2");
    assert_eq!(reloaded.cubesandbox_api_url, "http://127.0.0.1:3999");
    assert!(reloaded.allow_internet_access);
    assert_eq!(reloaded.fallback_provider.as_deref(), Some("docker"));

    // Verify secret key is never written into KV storage JSON.
    let stored_kv = kernel
        .storage_port()
        .unwrap()
        .get_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(stored_kv.get("cubesandbox_api_key").is_none());
}

#[tokio::test]
async fn unload_plugin_destroys_active_sandboxes_via_on_dispose_async() {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockCloudSandboxProvider::with_id(
        "mock",
        "Mock Cloud Sandbox",
        dir.path().to_path_buf(),
    ));
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(Arc::clone(&mock) as Arc<dyn CloudSandboxProvider>);
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "active_provider": "mock", "fallback_enabled": false })),
    )
    .await;
    assert_eq!(resp.status, 200);

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let out = bound
        .0
        .exec_for_session(
            "tenant-1",
            Some("sess-1"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["alive".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(mock.list_sandboxes(None).await.unwrap().len(), 1);

    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    assert!(
        mock.list_sandboxes(None).await.unwrap().is_empty(),
        "unload_plugin must destroy all active sandboxes via on_dispose_async"
    );
}

#[tokio::test]
async fn fallback_degradation_updates_status_and_publishes_degraded_event() {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = closed.local_addr().unwrap().port();
    drop(closed);

    let dir = tempfile::tempdir().unwrap();
    let fallback_mock = Arc::new(MockCloudSandboxProvider::with_id(
        "mock-fallback",
        "Mock Fallback",
        dir.path().to_path_buf(),
    ));
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(fallback_mock);
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let cfg_resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "active_provider": "cubesandbox",
            "fallback_provider": "mock-fallback",
            "fallback_enabled": true,
            "cubesandbox_api_url": format!("http://127.0.0.1:{dead_port}")
        })),
    )
    .await;
    assert_eq!(cfg_resp.status, 200);

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
    kernel.events().subscribe(
        "test.observer",
        TOPIC_SANDBOX_PROVIDER_DEGRADED,
        "*",
        Arc::new(move |env| {
            let tx = ev_tx.clone();
            Box::pin(async move {
                let _ = tx.send(env);
            })
        }),
        kernel.context().effects(),
    );

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let res = bound
        .0
        .exec_for_session(
            "tenant-1",
            Some("sess-fb"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["degraded-ok".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(res.backend.as_deref(), Some("mock-fallback"));
    assert_eq!(res.stdout.trim(), "degraded-ok");

    let status_resp = call_route(&kernel, "GET", "/status", None).await;
    assert_eq!(status_resp.status, 200);
    let status: CloudSandboxStatusDto = serde_json::from_slice(&body_bytes(status_resp)).unwrap();
    assert_eq!(status.active_provider, "cubesandbox");
    assert_eq!(status.effective_provider, "mock-fallback");
    assert!(status.degraded);
    assert!(status.fallback_reason.is_some());

    let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
        .await
        .expect("degraded event must be published")
        .expect("event envelope");
    assert_eq!(ev.payload["primary_provider"], "cubesandbox");
    assert_eq!(ev.payload["fallback_provider"], "mock-fallback");
}

#[tokio::test]
async fn configure_preserves_live_cubesandbox_session_and_docker_provider_instance() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let srv = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let req_line = req.lines().next().unwrap_or("");
            let (status, body) = if req_line.starts_with("POST /sandboxes ") {
                (
                    "201 Created",
                    json!({
                        "sandboxID": "cube-live-1",
                        "templateID": "base",
                        "envdAccessToken": "tok-live-secret",
                        "domain": "cube.local"
                    })
                    .to_string(),
                )
            } else if req_line.starts_with("GET /sandboxes/") {
                (
                    "200 OK",
                    json!({
                        "sandboxID": "cube-live-1",
                        "templateID": "base",
                        "state": "running"
                    })
                    .to_string(),
                )
            } else if req_line.starts_with("GET /health ") {
                ("204 No Content", String::new())
            } else if req_line.starts_with("POST /process.Process/Start ") {
                let body_str = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                let parsed: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                let cmd = parsed["process"]["args"][2].as_str().unwrap_or("");
                (
                    "200 OK",
                    json!({
                        "exitCode": 0,
                        "stdout": format!("ran:{cmd}"),
                        "stderr": ""
                    })
                    .to_string(),
                )
            } else if req_line.starts_with("DELETE /sandboxes/") {
                ("204 No Content", String::new())
            } else {
                ("404 Not Found", String::new())
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let init_cfg = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "active_provider": "cubesandbox",
            "cubesandbox_api_url": format!("http://127.0.0.1:{port}"),
            "cubesandbox_domain": "cube.local",
            "cubesandbox_proxy_node_ip": "127.0.0.1",
            "cubesandbox_proxy_port": port
        })),
    )
    .await;
    assert_eq!(init_cfg.status, 200);

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let docker_before = bound.0.registry().get("docker").unwrap();

    let exec1 = bound
        .0
        .exec_for_session(
            "t1",
            Some("s-live"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["turn1".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exec1.exit_code, 0);
    assert!(exec1.stdout.contains("turn1"));

    // Reconfigure an unrelated Docker image field while s-live is active on cubesandbox.
    let update_cfg = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "docker_image": "other/img:v2" })),
    )
    .await;
    assert_eq!(update_cfg.status, 200);

    let docker_after = bound.0.registry().get("docker").unwrap();
    assert!(
        Arc::ptr_eq(&docker_before, &docker_after),
        "POST /configure must reconfigure DockerCloudSandboxProvider in-place"
    );

    // Second exec on the existing live CubeSandbox session MUST succeed with preserved token!
    let exec2 = bound
        .0
        .exec_for_session(
            "t1",
            Some("s-live"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["turn2".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exec2.exit_code, 0);
    assert!(exec2.stdout.contains("turn2"));

    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();
}

#[tokio::test]
async fn configure_rejects_os_local_and_local_even_when_fallback_disabled() {
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    for bad_fb in ["os_local", "local", "  LOCAL  ", "OS_LOCAL"] {
        let resp = call_route(
            &kernel,
            "POST",
            "/configure",
            Some(json!({
                "fallback_provider": bad_fb,
                "fallback_enabled": false
            })),
        )
        .await;
        assert_eq!(
            resp.status, 400,
            "fallback_provider='{bad_fb}' must return 400 even when fallback_enabled=false"
        );
    }

    // Confirm ScopedStoragePort was never poisoned with os_local/local.
    let stored = kernel
        .storage_port()
        .unwrap()
        .get_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
        )
        .await
        .unwrap();
    if let Some(val) = stored {
        let fb = val
            .get("fallback_provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(!fb.eq_ignore_ascii_case("os_local") && !fb.eq_ignore_ascii_case("local"));
    }
}
