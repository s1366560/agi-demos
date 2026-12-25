//! Stage 2B isolated regression tests for `agistack.cloud-sandbox` explicit durable mode:
//! - Explicit `durable_volume` opt-in locks out fallback degradation, rejects unsupported providers
//!   and `ephemeral` lifecycle, and persists across plugin reload without silent downgrade.
//! - Legacy `ephemeral_local_dev` default remains intact and honestly reports non-durable status.
//! - Graceful plugin disposal (`on_dispose_async`) detaches local leases in `durable_volume` mode
//!   without sending remote `DELETE /sandboxes/{id}` against shared persistent workspaces.
//! - Mode transitions fail closed when active leases exist without corrupting persisted KV config.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_plugin_sdk::native::{PluginHttpBody, PluginHttpRequest};
use agistack_runtime::{HostKernel, PrincipalContext, SandboxExecRequest};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_sandbox_provider::{
    generate_scoped_volume_id, BoundCloudSandboxHandle, CloudSandboxProvider,
    MockCloudSandboxProvider, SandboxProviderError, VolumeMountSpec, WorkspacePersistenceMode,
};
use serde_json::{json, Value};

use super::*;

fn body_json(resp: agistack_plugin_sdk::native::PluginHttpResponse) -> Value {
    let bytes = match resp.body {
        PluginHttpBody::Bytes(b) => b,
        PluginHttpBody::Stream(_) => panic!("expected buffered body"),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "expected valid JSON body ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    })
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

struct LoopbackCubeStub {
    port: u16,
    stop: Arc<AtomicBool>,
    delete_calls: Arc<AtomicUsize>,
    sandboxes: Arc<Mutex<HashMap<String, Value>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackCubeStub {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let delete_calls = Arc::new(AtomicUsize::new(0));
        let sandboxes: Arc<Mutex<HashMap<String, Value>>> = Arc::new(Mutex::new(HashMap::new()));

        let stop_srv = Arc::clone(&stop);
        let del_srv = Arc::clone(&delete_calls);
        let sbx_srv = Arc::clone(&sandboxes);
        let thread = std::thread::spawn(move || {
            let mut next_id = 0usize;
            while !stop_srv.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 16384];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let req_line = req.lines().next().unwrap_or("");
                let body_str = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");

                let (status, body) = if req_line.starts_with("POST /sandboxes ") {
                    next_id += 1;
                    let id = format!("cube-dur-{next_id}");
                    let parsed: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                    let mounts = parsed
                        .get("volumeMounts")
                        .cloned()
                        .unwrap_or_else(|| json!([]));
                    let metadata = parsed.get("metadata").cloned().unwrap_or_else(|| json!({}));
                    let entry = json!({
                        "sandboxID": id,
                        "templateID": parsed.get("templateID").and_then(Value::as_str).unwrap_or("base"),
                        "state": "running",
                        "envdAccessToken": format!("tok-{id}"),
                        "domain": "cube.local",
                        "volumeMounts": mounts,
                        "metadata": metadata,
                    });
                    sbx_srv.lock().unwrap().insert(id, entry.clone());
                    ("201 Created", entry.to_string())
                } else if req_line.starts_with("GET /sandboxes ") {
                    let list: Vec<Value> = sbx_srv.lock().unwrap().values().cloned().collect();
                    ("200 OK", Value::Array(list).to_string())
                } else if req_line.starts_with("GET /sandboxes/") {
                    let id = req_line
                        .trim_start_matches("GET /sandboxes/")
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    match sbx_srv.lock().unwrap().get(id).cloned() {
                        Some(v) => ("200 OK", v.to_string()),
                        None => ("404 Not Found", json!({"message": "not found"}).to_string()),
                    }
                } else if req_line.starts_with("DELETE /sandboxes/") {
                    del_srv.fetch_add(1, Ordering::SeqCst);
                    let id = req_line
                        .trim_start_matches("DELETE /sandboxes/")
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    sbx_srv.lock().unwrap().remove(id);
                    ("204 No Content", String::new())
                } else if req_line.starts_with("GET /health ") {
                    ("204 No Content", String::new())
                } else {
                    ("404 Not Found", json!({"message": "unhandled"}).to_string())
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        Self {
            port,
            stop,
            delete_calls,
            sandboxes,
            thread: Some(thread),
        }
    }
}

impl Drop for LoopbackCubeStub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[tokio::test]
async fn durable_mode_explicit_configure_locks_fallback_persists_and_reports_honestly() {
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    // Legacy non-durable default must remain intact and honestly report non-durable status.
    let initial = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(initial["persistence_mode"], "ephemeral_local_dev");
    assert_eq!(initial["durable_workspace_supported"], false);
    assert_eq!(initial["fallback_enabled"], true);
    assert_eq!(initial["capabilities"]["supports_durable_workspace"], true);
    assert_eq!(initial["capabilities"]["supports_volumes"], true);

    // /providers truthfully distinguishes CubeSandbox vs Docker durable capabilities.
    let providers = body_json(call_route(&kernel, "GET", "/providers", None).await);
    let docker_entry = providers["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["provider_id"] == "docker")
        .unwrap();
    assert_eq!(
        docker_entry["capabilities"]["supports_durable_workspace"],
        false
    );
    assert_eq!(docker_entry["capabilities"]["supports_volumes"], false);

    // Explicitly opt into durable_volume mode: fallback automatically disabled, durable reported.
    let enable_resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "persistence_mode": "durable_volume" })),
    )
    .await;
    assert_eq!(enable_resp.status, 200);

    let durable_st = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(durable_st["persistence_mode"], "durable_volume");
    assert_eq!(durable_st["durable_workspace_supported"], true);
    assert_eq!(durable_st["fallback_enabled"], false);
    assert!(durable_st["fallback_provider"].is_null());
    assert_eq!(durable_st["degraded"], false);

    // Reject every forbidden mutation while durable_volume is active.
    for payload in [
        json!({ "fallback_enabled": true }),
        json!({ "fallback_provider": "docker" }),
        json!({ "active_provider": "docker" }),
        json!({ "lifecycle": "ephemeral" }),
        json!({ "persistence_mode": "unknown_mode" }),
    ] {
        let bad = call_route(&kernel, "POST", "/configure", Some(payload.clone())).await;
        assert_eq!(
            bad.status, 400,
            "expected 400 for forbidden durable payload {payload}"
        );
    }

    // Persists durable_volume cleanly across plugin reload.
    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let reloaded = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(reloaded["persistence_mode"], "durable_volume");
    assert_eq!(reloaded["durable_workspace_supported"], true);
    assert_eq!(reloaded["fallback_enabled"], false);
    assert!(reloaded["fallback_provider"].is_null());

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    assert_eq!(
        bound.0.persistence_mode(),
        WorkspacePersistenceMode::DurableVolume
    );
}

#[tokio::test]
async fn durable_mode_forbids_silent_downgrade_on_cubesandbox_outage() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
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

    // Explicitly reject combining durable_volume with fallback_enabled=true.
    let bad = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "persistence_mode": "durable_volume",
            "fallback_provider": "mock-fallback",
            "fallback_enabled": true,
            "cubesandbox_api_url": format!("http://127.0.0.1:{dead_port}")
        })),
    )
    .await;
    assert_eq!(bad.status, 400);

    // Valid durable_volume config pointing at unreachable CubeAPI.
    let ok = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "persistence_mode": "durable_volume",
            "active_provider": "cubesandbox",
            "cubesandbox_api_url": format!("http://127.0.0.1:{dead_port}")
        })),
    )
    .await;
    assert_eq!(ok.status, 200);

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let vol_id = generate_scoped_volume_id("t1", "p-outage").unwrap();
    bound
        .0
        .bind_session_volume_mounts(
            "t1",
            "s-outage",
            vec![VolumeMountSpec {
                volume_id: vol_id,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();

    let exec_err = bound
        .0
        .exec_for_session(
            "t1",
            Some("s-outage"),
            SandboxExecRequest {
                command: "echo".into(),
                args: vec!["must-not-downgrade".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            exec_err,
            SandboxProviderError::Transport(_) | SandboxProviderError::Unavailable(_, _)
        ),
        "expected fail-closed Transport/Unavailable without silent fallback; got {exec_err:?}"
    );

    let st = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(st["persistence_mode"], "durable_volume");
    assert_eq!(st["effective_provider"], "cubesandbox");
    assert_eq!(st["degraded"], false);
    assert_eq!(st["fallback_enabled"], false);
}

#[tokio::test]
async fn durable_mode_activation_rejects_unsupported_provider_and_ephemeral_lifecycle() {
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());

    // Stored durable_volume + docker MUST fail activation fail-closed (never silently downgrade).
    let kernel_docker = HostKernel::new("cloud");
    kernel_docker
        .storage_port()
        .unwrap()
        .set_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
            json!({
                "persistence_mode": "durable_volume",
                "active_provider": "docker"
            }),
        )
        .await
        .unwrap();
    let err_docker = kernel_docker
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap_err();
    assert!(
        err_docker
            .to_string()
            .to_ascii_lowercase()
            .contains("durable"),
        "expected durable rejection on docker activation; got: {err_docker}"
    );

    // Stored durable_volume + ephemeral lifecycle MUST fail activation fail-closed.
    let kernel_eph = HostKernel::new("cloud");
    kernel_eph
        .storage_port()
        .unwrap()
        .set_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
            json!({
                "persistence_mode": "durable_volume",
                "active_provider": "cubesandbox",
                "lifecycle": "ephemeral"
            }),
        )
        .await
        .unwrap();
    let err_eph = kernel_eph
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap_err();
    assert!(
        err_eph
            .to_string()
            .to_ascii_lowercase()
            .contains("ephemeral")
            || err_eph.to_string().to_ascii_lowercase().contains("durable"),
        "expected durable lifecycle rejection; got: {err_eph}"
    );

    // Settings overlay specifying only persistence_mode=durable_volume on default cubesandbox
    // succeeds and normalizes fallback_enabled=false despite legacy manifest default.
    let kernel_ok = HostKernel::new("cloud");
    kernel_ok
        .storage_port()
        .unwrap()
        .set_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
            json!({ "persistence_mode": "durable_volume" }),
        )
        .await
        .unwrap();
    kernel_ok
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();
    let st = body_json(call_route(&kernel_ok, "GET", "/status", None).await);
    assert_eq!(st["persistence_mode"], "durable_volume");
    assert_eq!(st["durable_workspace_supported"], true);
    assert_eq!(st["fallback_enabled"], false);
    assert!(st["fallback_provider"].is_null());
}

#[tokio::test]
async fn durable_mode_dispose_detaches_local_leases_without_destroying_remote_workspace() {
    let stub = LoopbackCubeStub::start();
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default());
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let cfg = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "persistence_mode": "durable_volume",
            "active_provider": "cubesandbox",
            "cubesandbox_api_url": format!("http://127.0.0.1:{}", stub.port),
            "cubesandbox_domain": "cube.local",
            "cubesandbox_proxy_node_ip": "127.0.0.1",
            "cubesandbox_proxy_port": stub.port
        })),
    )
    .await;
    assert_eq!(cfg.status, 200);

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let vol_id = generate_scoped_volume_id("t1", "p-dispose").unwrap();
    bound
        .0
        .bind_session_volume_mounts(
            "t1",
            "s-persist",
            vec![VolumeMountSpec {
                volume_id: vol_id,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();

    let (_p, lease) = bound
        .0
        .ensure_session_sandbox("t1", "s-persist", None, None)
        .await
        .unwrap();
    assert_eq!(stub.sandboxes.lock().unwrap().len(), 1);

    // Graceful unload in durable_volume mode MUST detach local leases ONLY — ZERO remote DELETEs!
    kernel
        .unload_plugin("agistack.cloud-sandbox", false)
        .await
        .unwrap();
    assert_eq!(
        stub.delete_calls.load(Ordering::SeqCst),
        0,
        "durable mode plugin dispose MUST NOT destroy remote shared persistent sandboxes"
    );
    assert!(
        stub.sandboxes
            .lock()
            .unwrap()
            .contains_key(&lease.sandbox_id),
        "remote durable sandbox must survive Pod/plugin shutdown intact"
    );
}

#[tokio::test]
async fn mode_transitions_fail_closed_when_active_leases_exist_and_docker_reports_non_durable() {
    let dir = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockCloudSandboxProvider::with_id(
        "mock",
        "Mock Local Sandbox",
        dir.path().to_path_buf(),
    ));
    let stub = LoopbackCubeStub::start();
    let kernel = HostKernel::new("cloud");
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(Arc::clone(&mock) as Arc<dyn CloudSandboxProvider>);
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    // Switching to docker in ephemeral_local_dev reports honest non-durable status.
    let docker_resp = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "active_provider": "docker", "fallback_enabled": false })),
    )
    .await;
    assert_eq!(docker_resp.status, 200);
    let docker_st = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(docker_st["active_provider"], "docker");
    assert_eq!(docker_st["persistence_mode"], "ephemeral_local_dev");
    assert_eq!(docker_st["durable_workspace_supported"], false);
    assert_eq!(
        docker_st["capabilities"]["supports_durable_workspace"],
        false
    );

    // Start an ephemeral lease on mock, then attempt switching to durable_volume -> MUST reject (409)
    // WITHOUT corrupting persisted KV config.
    assert_eq!(
        call_route(
            &kernel,
            "POST",
            "/configure",
            Some(json!({ "active_provider": "mock", "fallback_enabled": false })),
        )
        .await
        .status,
        200
    );
    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let (_p, eph_lease) = bound
        .0
        .ensure_session_sandbox("t1", "s-eph", None, None)
        .await
        .unwrap();

    let switch_up = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "active_provider": "cubesandbox",
            "persistence_mode": "durable_volume",
            "cubesandbox_api_url": format!("http://127.0.0.1:{}", stub.port),
            "cubesandbox_domain": "cube.local",
            "cubesandbox_proxy_node_ip": "127.0.0.1",
            "cubesandbox_proxy_port": stub.port
        })),
    )
    .await;
    assert_eq!(
        switch_up.status, 409,
        "enabling durable_volume with active ephemeral lease must fail closed with 409"
    );
    let stored = kernel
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
    assert_ne!(
        stored.get("persistence_mode").and_then(Value::as_str),
        Some("durable_volume"),
        "failed mode transition MUST NOT persist durable_volume to KV storage"
    );

    // Destroy ephemeral lease -> switching to durable_volume now succeeds.
    bound
        .0
        .destroy_sandbox_by_id("t1", &eph_lease.sandbox_id)
        .await
        .unwrap();
    let switch_ok = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "active_provider": "cubesandbox",
            "persistence_mode": "durable_volume",
            "cubesandbox_api_url": format!("http://127.0.0.1:{}", stub.port),
            "cubesandbox_domain": "cube.local",
            "cubesandbox_proxy_node_ip": "127.0.0.1",
            "cubesandbox_proxy_port": stub.port
        })),
    )
    .await;
    assert_eq!(switch_ok.status, 200);

    // Start a durable lease -> attempting to downgrade back to ephemeral_local_dev MUST fail (409).
    let vol_id = generate_scoped_volume_id("t1", "p-nodowngrade").unwrap();
    bound
        .0
        .bind_session_volume_mounts(
            "t1",
            "s-dur",
            vec![VolumeMountSpec {
                volume_id: vol_id,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();
    let (_p, dur_lease) = bound
        .0
        .ensure_session_sandbox("t1", "s-dur", None, None)
        .await
        .unwrap();

    let downgrade = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "persistence_mode": "ephemeral_local_dev" })),
    )
    .await;
    assert_eq!(
        downgrade.status, 409,
        "downgrading durable_volume -> ephemeral_local_dev with active lease must fail closed with 409"
    );
    assert_eq!(
        bound.0.persistence_mode(),
        WorkspacePersistenceMode::DurableVolume
    );

    // Clean up durable lease -> explicit switch back to ephemeral_local_dev succeeds.
    bound
        .0
        .destroy_sandbox_by_id("t1", &dur_lease.sandbox_id)
        .await
        .unwrap();
    assert_eq!(
        call_route(
            &kernel,
            "POST",
            "/configure",
            Some(json!({ "persistence_mode": "ephemeral_local_dev" })),
        )
        .await
        .status,
        200
    );
    let final_st = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(final_st["persistence_mode"], "ephemeral_local_dev");
    assert_eq!(final_st["durable_workspace_supported"], false);
}
