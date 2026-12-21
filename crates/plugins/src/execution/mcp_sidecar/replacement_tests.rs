use super::*;
use crate::{fiber_bridge::InstalledPackageState, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginHttpRequest, RuntimeError};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

const ID: &str = "demo.sidecar";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Ready,
    Closed,
    NoTools,
    Malformed,
    Failed,
}

impl Reply {
    fn response(self) -> RuntimeResult<Value> {
        match self {
            Self::Ready => Ok(json!({"connected":true, "tool_count":1})),
            Self::Closed => Err(RuntimeError::Other(
                "MCP sidecar closed during handshake".into(),
            )),
            Self::NoTools => Ok(json!({"connected":false, "tool_count":0, "error":"no_tools"})),
            Self::Malformed => Ok(json!({"error":"no_tools"})),
            Self::Failed => Err(RuntimeError::Other("MCP sidecar handshake failed".into())),
        }
    }
}

async fn status(kernel: &HostKernel) -> Value {
    let route = kernel.routes().match_route(ID, "GET", "/status").unwrap();
    let response = (route.handler)(PluginHttpRequest {
        method: "GET".into(),
        plugin_id: ID.into(),
        relative_path: "/status".into(),
        full_path: format!("/api/v1/p/{ID}/status"),
        path_params: Default::default(),
        query: Default::default(),
        headers: Default::default(),
        body: vec![],
        principal: PrincipalContext::local_desktop(),
        trace_id: "test".into(),
    })
    .await;
    let body: Value = serde_json::from_slice(response.body_bytes()).unwrap();
    body["servers"][0].clone()
}

async fn replace(old: Reply, new: Reply, changes: Value, expected: bool) {
    replace_with_workspace(old, new, changes, None, expected).await;
}

async fn replace_with_workspace(
    old: Reply,
    new: Reply,
    changes: Value,
    next: Option<(&'static str, u64)>,
    expected: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("desktop");
    let manager = PluginManager::new(
        "desktop",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    for topic in [
        "mcp.server.connect",
        "mcp.server.disconnect",
        "mcp.server.status",
    ] {
        kernel
            .events()
            .handle(
                "provider",
                topic,
                Arc::new(move |event| {
                    let reply = if event.topic != "mcp.server.connect" {
                        Reply::Ready
                    } else if event.payload["replacing"] == true {
                        new
                    } else {
                        old
                    };
                    Box::pin(async move { reply.response() })
                }),
                kernel.context().effects(),
            )
            .unwrap();
    }

    let raw = json!({"name":"demo", "transport":"stdio", "sidecar_bin":"demo-mcp"});
    let mut manifest: PluginManifestV2 = serde_json::from_value(json!({
        "schema_version":"2.1", "id":ID, "name":"Example", "version":"0.2.1",
        "runtime":{"kind":"mcp","mcp_servers":[raw]},
        "permissions":{"required":["route:register:/status","event:request:mcp.server.connect",
          "event:request:mcp.server.status","event:request:mcp.server.disconnect"]},
        "routes":[{"method":"GET","path":"/status"}]
    }))
    .unwrap();
    if let Some(next) = next {
        struct MockWorkspace {
            initial: Arc<AtomicBool>,
            next: (&'static str, u64),
        }
        #[async_trait::async_trait]
        impl agistack_runtime::ZeroPrivilegePlugin for MockWorkspace {
            fn manifest(&self) -> PluginManifestV2 {
                serde_json::from_value(json!({
                    "schema_version": "2.1",
                    "id": "agistack.dev-workspace",
                    "name": "Mock Workspace",
                    "version": "0.1.0",
                    "provides": ["capability:dev-workspace"],
                    "runtime": { "kind": "native_module", "entry": "mock" },
                    "permissions": { "required": ["event:handle:workspace.snapshot"] }
                }))
                .unwrap()
            }
            async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
                let initial = Arc::clone(&self.initial);
                let next = self.next;
                host.events_handle(
                    "workspace.snapshot",
                    Arc::new(move |_| {
                        let (root, revision) = if initial.swap(false, Ordering::Relaxed) {
                            ("/one", 1)
                        } else {
                            next
                        };
                        Box::pin(async move { Ok(json!({"root":root, "revision":revision})) })
                    }),
                )
            }
        }
        kernel
            .mount_plugin(
                Arc::new(MockWorkspace {
                    initial: Arc::new(AtomicBool::new(true)),
                    next,
                }),
                None,
                None,
            )
            .await
            .unwrap();
        manifest.runtime.mcp_servers[0]["workspace_snapshot"] = json!(true);
        manifest.permissions.required.extend([
            "event:request:workspace.snapshot".into(),
            "event:subscribe:workspace.switched".into(),
            "event:subscribe:workspace.reload".into(),
            "event:subscribe:host.plugin.activated".into(),
            "event:subscribe:host.plugin.deactivated".into(),
        ]);
    }
    let mut pkg = InstalledPackageState {
        package_binding: None,
        client_assets: None,
        dir: dir.path().to_owned(),
        manifest,
        source: "test".into(),
        readme: None,
    };
    manager
        .mount_installed_package(&pkg, None, false)
        .await
        .unwrap();
    assert_eq!(status(&kernel).await["connected"], old == Reply::Ready);

    pkg.manifest.version = "0.3.1".into();
    pkg.manifest.runtime.parallel = true;
    let raw = &mut pkg.manifest.runtime.mcp_servers[0];
    raw["program"] = json!("demo-mcp");
    raw.as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    let target = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let folder = dir.path().join("programs").join(target);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join(format!("demo-mcp{}", std::env::consts::EXE_SUFFIX)),
        b"fixture",
    )
    .unwrap();
    crate::program::stage_program(dir.path(), dir.path(), raw).unwrap();

    let batch = kernel.defer_lifecycle([ID].into_iter()).unwrap();
    let result = batch
        .view()
        .run(async {
            kernel.unload_plugin(ID, false).await.unwrap();
            manager.mount_installed_package(&pkg, None, true).await
        })
        .await;
    assert_eq!(result.is_ok(), expected, "{old:?} -> {new:?}: {result:?}");
    if expected {
        batch.commit().await;
    } else {
        batch.rollback().await;
    }
    let server = status(&kernel).await;
    assert_eq!(server["program_sha256"].is_string(), expected);
    assert_eq!(
        server["connected"],
        if expected { new } else { old } == Reply::Ready
    );
    if expected && new != Reply::Ready {
        assert_eq!(server["tool_count"], 0);
        assert_eq!(server["retryable"], true);
        assert_eq!(
            server["error"],
            if new == Reply::NoTools {
                "no_tools"
            } else {
                "connection_failed"
            }
        );
    }
    kernel.dispose().await;
}

#[tokio::test]
async fn update_offline_optional_sidecar_keeps_its_actual_degraded_status() {
    for offline in [Reply::NoTools, Reply::Closed] {
        replace(offline, offline, json!({}), true).await;
        replace(offline, Reply::Ready, json!({}), true).await;
    }
}

#[tokio::test]
async fn replacing_an_optional_sidecar_rejects_new_failures_changed_targets_or_required_peers() {
    for offline in [Reply::NoTools, Reply::Closed] {
        replace(Reply::Ready, offline, json!({}), false).await;
        replace(offline, offline, json!({"required":true}), false).await;
        replace(offline, offline, json!({"args":["--other"]}), false).await;
    }
    replace(Reply::NoTools, Reply::Closed, json!({}), false).await;
    replace(Reply::Closed, Reply::Failed, json!({}), false).await;
    replace(Reply::Failed, Reply::Failed, json!({}), false).await;
    replace(Reply::Malformed, Reply::Malformed, json!({}), false).await;
}

#[tokio::test]
async fn empty_catalog_can_only_remain_offline_for_the_same_workspace_snapshot() {
    for (snapshot, expected) in [
        (("/one", 1), true),
        (("/other", 1), false),
        (("/one", 2), false),
    ] {
        replace_with_workspace(
            Reply::NoTools,
            Reply::NoTools,
            json!({}),
            Some(snapshot),
            expected,
        )
        .await;
    }
}
